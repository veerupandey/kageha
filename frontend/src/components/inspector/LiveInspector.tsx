import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { ChangeEvent, ComponentProps, KeyboardEvent, MouseEvent, PointerEvent, RefObject, WheelEvent } from "react";
import * as Popover from "@radix-ui/react-popover";
import {
  ArrowLeft,
  ArrowRight,
  Check,
  ChevronDown,
  Copy,
  ExternalLink,
  Globe,
  Hand,
  Lock,
  Maximize2,
  Monitor,
  MoreHorizontal,
  Pause,
  Play,
  Plus,
  RefreshCw,
  RotateCw,
  Smartphone,
  Terminal,
  Upload,
  X,
} from "lucide-react";
import { api } from "../../lib/api";
import { useAppStore } from "../../store/appStore";
import { dedupeActivityLabel } from "../chat/toolFormat";

type RecordValue = Record<string, unknown>;
type ViewportMode = "fit" | "desktop" | "mobile";
type AgentCursorPhase =
  | "idle"
  | "browsing"
  | "clicking"
  | "scrolling"
  | "typing"
  | "loading"
  | "done";

interface AgentCursorState {
  active: boolean;
  x: number;
  y: number;
  viewport_w: number;
  viewport_h: number;
  phase: AgentCursorPhase;
  click_seq: number;
  cursor_seq: number;
  intent: string;
  label: string;
  updated_ms: number;
}

const VIEWPORT_PRESETS: Record<
  Exclude<ViewportMode, "fit">,
  { label: string; width: number; height: number; mobile: boolean }
> = {
  desktop: { label: "Desktop 1280×800", width: 1280, height: 800, mobile: false },
  mobile: { label: "Mobile 390×844", width: 390, height: 844, mobile: true },
};

const VALID_PHASES = new Set<AgentCursorPhase>([
  "idle",
  "browsing",
  "clicking",
  "scrolling",
  "typing",
  "loading",
  "done",
]);

const iconBtn =
  "flex h-6 w-6 shrink-0 items-center justify-center rounded-md text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-35 focus-visible:outline-2 focus-visible:outline-[var(--accent)]";
const record = (value: unknown): RecordValue =>
  value !== null && typeof value === "object" && !Array.isArray(value)
    ? (value as RecordValue)
    : {};
const message = (error: unknown) =>
  error instanceof Error ? error.message : "The command failed. Try again.";

function IconButton({ label, title = label, className = iconBtn, ...props }: ComponentProps<"button"> & { label: string }) {
  return <button type="button" aria-label={label} title={title} className={className} {...props} />;
}

function LiveOption({ selected, children, ...props }: ComponentProps<"button"> & { selected: boolean }) {
  return <button type="button" aria-pressed={selected} {...props}
    className={`flex w-full items-center gap-2 rounded-md px-2 py-1.5 text-left text-[13px] hover:bg-[var(--surface-hover)] ${selected ? "text-[var(--accent)]" : "text-[var(--text-secondary)]"}`}>{children}</button>;
}

function LiveError({ error, onDismiss }: { error: string | null; onDismiss?: () => void }) {
  return error && (
    <div role="alert" className="flex max-h-24 shrink-0 items-start justify-between gap-2 overflow-y-auto border-b border-[var(--danger)]/25 bg-[var(--danger-soft)] px-3 py-1.5 text-xs text-[var(--danger)]">
      <p className="min-w-0 flex-1 break-words [overflow-wrap:anywhere]">{error}</p>
      {onDismiss && (
        <button type="button" aria-label="Dismiss error" onClick={onDismiss}
          className="flex h-4 w-4 shrink-0 items-center justify-center rounded opacity-70 transition hover:opacity-100">
          <X size={11} />
        </button>
      )}
    </div>
  );
}

function PreviewFrame({ cursor, taken, width, height, children, ...props }: ComponentProps<"div"> & {
  cursor: AgentCursorState | null; taken: boolean; width: number; height: number;
}) {
  return <div {...props}>{children}
    <AgentCursorOverlay cursor={cursor} taken={taken} fallbackWidth={width} fallbackHeight={height} />
  </div>;
}

function revokeBlobUrl(url: string) {
  if (url.startsWith("blob:")) URL.revokeObjectURL(url);
}

function websocketUrl(path: string) {
  const url = new URL(path, window.location.href);
  url.protocol = window.location.protocol === "https:" ? "wss:" : "ws:";
  return url;
}

function readSocketMessage(event: MessageEvent<unknown>, onJson: (data: RecordValue) => void,
  onFrame: (data: ArrayBuffer | Blob) => void) {
  if (event.data instanceof ArrayBuffer || event.data instanceof Blob) {
    onFrame(event.data);
  } else if (typeof event.data === "string") {
    try { onJson(record(JSON.parse(event.data))); }
    catch { /* Malformed protocol messages must not clear the current frame. */ }
  }
}

const pendingLiveReads = new Map<string, Promise<RecordValue>>();
function liveRead(key: string, read: () => Promise<RecordValue>) {
  const pending = pendingLiveReads.get(key);
  if (pending) return pending;
  const request = read().finally(() => {
    if (pendingLiveReads.get(key) === request) pendingLiveReads.delete(key);
  });
  pendingLiveReads.set(key, request);
  return request;
}

function closeSocket(ws: WebSocket) {
  ws.onmessage = null;
  ws.onerror = null;
  ws.onclose = null;
  // Closing a CONNECTING socket emits a browser error. Finish the handshake
  // before closing, without letting any application callbacks run.
  if (ws.readyState === WebSocket.CONNECTING) ws.onopen = () => { ws.onopen = null; ws.close(); };
  else { ws.onopen = null; ws.close(); }
}

// Both browser channels share reconnect/cleanup behavior, but keep their own protocol handlers.
function reconnectingSocket(path: string, target: RefObject<WebSocket | null>, handlers: {
  open?: () => void; close?: () => void; error?: () => void;
  message: (event: MessageEvent<unknown>) => void;
}) {
  let disposed = false;
  let backoffMs = 500;
  let retryTimer: number | undefined;
  let current: WebSocket;
  const connect = () => {
    if (disposed) return;
    const ws = new WebSocket(websocketUrl(path));
    current = target.current = ws;
    ws.binaryType = "arraybuffer";
    ws.onopen = () => {
      if (disposed) return;
      backoffMs = 500;
      handlers.open?.();
    };
    ws.onmessage = (event) => { if (!disposed) handlers.message(event); };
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

function framePoint(event: { clientX: number; clientY: number }, element: HTMLElement | null,
  width: number, height: number, bounded = false) {
  if (!element) return null;
  const rect = element.getBoundingClientRect();
  if (!rect.width || !rect.height || !width || !height) return null;
  const x = (event.clientX - rect.left) / rect.width;
  const y = (event.clientY - rect.top) / rect.height;
  if (!bounded) return { x: Math.round(x * width), y: Math.round(y * height) };
  if (x < 0 || y < 0 || x > 1 || y > 1) return null;
  return {
    x: clamp(Math.floor(x * width), 0, Math.max(0, Math.floor(width) - 1)),
    y: clamp(Math.floor(y * height), 0, Math.max(0, Math.floor(height) - 1)),
  };
}

function pointerInput(
  point: { x: number; y: number },
  event: PointerEvent<HTMLCanvasElement>,
  clickCountOverride?: number,
) {
  return {
    ...point,
    button: event.button === 2 ? "right" : event.button === 1 ? "middle" : "left",
    clickCount: clamp(clickCountOverride ?? (event.detail || 1), 1, 3),
    modifiers: eventModifiers(event),
  };
}

function acceptsKey(event: KeyboardEvent<HTMLElement>, taken: boolean, skipTab = false) {
  return taken && !event.nativeEvent.isComposing &&
    !["Meta", "Control", "Shift", "Alt", ...(skipTab ? ["Tab"] : [])].includes(event.key);
}

function keyInput(event: KeyboardEvent<HTMLElement>) {
  event.preventDefault();
  event.stopPropagation();
  return event.key.length === 1 && !event.metaKey && !event.ctrlKey && !event.altKey
    ? { text: event.key } : { key: formatKeyCombo(event) };
}

function useLiveCommand(alive: RefObject<boolean>, setError: (error: string | null) => void,
  setBusy: (busy: boolean) => void) {
  return async (task: () => Promise<void>, busy = true, onError?: (reason: unknown) => Promise<void> | void) => {
    if (busy) setBusy(true);
    setError(null);
    try {
      await task();
    } catch (reason) {
      if (alive.current && !(reason instanceof Error && reason.name === "AbortError")) {
        if (onError) await onError(reason);
        else setError(message(reason));
      }
    } finally {
      if (busy && alive.current) setBusy(false);
    }
  };
}

function clamp(value: number, min: number, max: number) {
  return Math.min(max, Math.max(min, value));
}

function eventModifiers(event: {
  altKey?: boolean;
  ctrlKey?: boolean;
  metaKey?: boolean;
  shiftKey?: boolean;
}) {
  return (
    (event.altKey ? 1 : 0) |
    (event.ctrlKey ? 2 : 0) |
    (event.metaKey ? 4 : 0) |
    (event.shiftKey ? 8 : 0)
  );
}

function formatKeyCombo(event: {
  metaKey?: boolean;
  ctrlKey?: boolean;
  altKey?: boolean;
  shiftKey?: boolean;
  key: string;
}) {
  return [
    event.metaKey && "Meta",
    event.ctrlKey && "Control",
    event.altKey && "Alt",
    event.shiftKey && "Shift",
    event.key === " " ? "Space" : event.key,
  ]
    .filter(Boolean)
    .join("+");
}

function parseAgentCursor(raw: unknown): AgentCursorState | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const obj = raw as RecordValue;
  const x = Number(obj.x);
  const y = Number(obj.y);
  if (!Number.isFinite(x) || !Number.isFinite(y)) return null;
  const active = obj.active === true;
  const rawPhase = typeof obj.phase === "string" ? (obj.phase as AgentCursorPhase) : "browsing";
  const phase: AgentCursorPhase = VALID_PHASES.has(rawPhase) ? rawPhase : "browsing";
  const updatedMs = Number(obj.updated_ms ?? obj.updatedMs);
  return {
    active,
    x,
    y,
    viewport_w: Number(obj.viewport_w ?? obj.viewportWidth) || 0,
    viewport_h: Number(obj.viewport_h ?? obj.viewportHeight) || 0,
    phase,
    click_seq: Number(obj.click_seq ?? obj.clickSeq) || 0,
    cursor_seq: Number(obj.cursor_seq ?? obj.cursorSeq) || 0,
    intent: typeof obj.intent === "string" ? obj.intent : "",
    label: typeof obj.label === "string" ? obj.label : "",
    updated_ms: Number.isFinite(updatedMs) && updatedMs > 0 ? updatedMs : active ? Date.now() : 0,
  };
}

function extractFileChooser(raw: unknown): RecordValue | null {
  const obj = record(raw);
  const id = obj.chooserId ?? obj.chooser_id ?? obj.id;
  if (typeof id === "string" && id.length > 0) return obj;
  return null;
}

function isTransientBindingError(text: string): boolean {
  return /browser_binding_changed|view changed|binding|generation|stale|target_not_owned/i.test(text);
}

function tabDisplayTitle(tab: RecordValue, index: number): string {
  const title = typeof tab.title === "string" ? tab.title.trim() : "";
  if (title) return title;
  const url = typeof tab.url === "string" ? tab.url.trim() : "";
  if (url) {
    try {
      const parsed = new URL(url);
      if (parsed.hostname) return parsed.hostname.replace(/^www\./, "");
    } catch {
      // Fall through to raw URL
    }
    return url;
  }
  return `Tab ${index + 1}`;
}

function safeExternalHttpUrl(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  try {
    const parsed = new URL(trimmed);
    return parsed.protocol === "http:" || parsed.protocol === "https:" ? parsed.href : null;
  } catch {
    return null;
  }
}

const OWNED_PROFILES = new Set(["private", "machine"]);
const isExternalProfile = (id: string) => !OWNED_PROFILES.has(id);

function formatProfileName(id: string): string {
  if (id === "private") return "Private browser";
  return id.charAt(0).toUpperCase() + id.slice(1);
}

function isLinuxProvider(provider: string) {
  return provider === "docker_desktop" || provider === "linux_host" || provider === "ssh_desktop";
}

function makeManualRequestId() {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return `man_${crypto.randomUUID().replace(/-/g, "")}`;
  }
  return `man_${Date.now()}_${Math.random().toString(36).slice(2, 10)}`;
}

/**
 * Decode binary media frame emitted by `computer_host::encode_ws_media_frame`.
 * Returns a JPEG Blob when format version === 1 and the JPEG flag (0x04) is set.
 */
function decodeComputerWsJpeg(
  buffer: ArrayBuffer,
): { blob: Blob; width: number; height: number } | null {
  if (buffer.byteLength < 29) return null;
  const view = new DataView(buffer);
  const version = view.getUint8(0);
  const flags = view.getUint8(1);
  if (version !== 1 || (flags & 0x04) === 0) return null;
  const width = view.getUint16(10, false);
  const height = view.getUint16(12, false);
  const codecLen = view.getUint8(22);
  const avccLen = view.getUint16(23, false);
  const sampleLen = view.getUint32(25, false);
  const offset = 29 + codecLen + avccLen;
  if (sampleLen === 0 || offset + sampleLen > buffer.byteLength) return null;
  const sample = new Uint8Array(buffer, offset, sampleLen);
  return { blob: new Blob([sample], { type: "image/jpeg" }), width, height };
}

function AgentCursorOverlay({
  cursor,
  taken,
  fallbackWidth,
  fallbackHeight,
}: {
  cursor: AgentCursorState | null;
  taken: boolean;
  fallbackWidth: number;
  fallbackHeight: number;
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
  return <div className="pointer-events-none absolute inset-0 z-20 overflow-hidden" aria-hidden="true">
    <div data-testid="agent-cursor" data-phase={cursor.phase} data-click-seq={cursor.click_seq} data-x={Math.round(cursor.x)}
      data-y={Math.round(cursor.y)}
      style={{ transform: `translate3d(${pctX}%, ${pctY}%, 0)`, transition: "transform 200ms ease-out" }}
      className="absolute inset-0">
      <svg width="20" height="22" viewBox="0 0 20 22" fill="var(--accent)" className="absolute -top-0.5 -left-0.5">
        <path d="M2.2 1.8L17.6 10.6L10.4 12.2L7.3 19.2L2.2 1.8Z" />
      </svg>
      {label && <span data-testid="agent-cursor-label" className={`absolute max-w-44 truncate rounded-md bg-[var(--surface-elevated)] px-2 py-1 text-xs text-[var(--text)] ${pctX > 72 ? "-translate-x-full -left-2" : "left-4"} ${pctY > 85 ? "-translate-y-full -top-2" : "top-4"}`}>{label}</span>}
    </div>
  </div>;
}

export function LiveInspector({ mode: requestedMode }: { mode?: "browser" | "computer" | "docker" } = {}) {
  const sessionId = useAppStore((s) => s.activeSessionId);
  const liveMode = useAppStore((s) => s.liveMode);
  const mode = requestedMode ?? liveMode;
  const handoff = useAppStore((s) =>
    s.activeSessionId ? s.runsById[s.activeSessionId]?.browserHandoff : null,
  );
  if (!sessionId) {
    return <p className="p-6 text-sm text-[var(--text-muted)]">
      Open a session to view its Agent panel.
    </p>;
  }

  return mode === "browser" ? <BrowserStage key={sessionId} sessionId={sessionId} handoff={handoff ?? null} /> : <DesktopStage key={`${sessionId}:${mode}`} sessionId={sessionId} mode={mode} />;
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
  const [frameDims, setFrameDims] = useState<{ width: number; height: number }>({
    width: 0,
    height: 0,
  });
  const [stageDims, setStageDims] = useState<{ width: number; height: number }>({
    width: 0,
    height: 0,
  });
  const [agentCursor, setAgentCursor] = useState<AgentCursorState | null>(null);
  const [viewportMode, setViewportMode] = useState<ViewportMode>("fit");
  const [menuOpen, setMenuOpen] = useState(false);
  const [tabsMenuOpen, setTabsMenuOpen] = useState(false);
  const [copiedUrl, setCopiedUrl] = useState(false);
  const [fileChooser, setFileChooser] = useState<RecordValue | null>(null);
  const [uploadingFiles, setUploadingFiles] = useState(false);

  const socket = useRef<WebSocket | null>(null);
  const liveSocket = useRef<WebSocket | null>(null);
  const stageRef = useRef<HTMLDivElement>(null);
  const canvasRef = useRef<HTMLCanvasElement>(null);
  const addressInputRef = useRef<HTMLInputElement>(null);
  const fileChooserInputRef = useRef<HTMLInputElement>(null);
  const activeTabRef = useRef<HTMLDivElement>(null);

  const stateRef = useRef(state);
  const viewportModeRef = useRef<ViewportMode>(viewportMode);
  const frameDimsRef = useRef<{ width: number; height: number }>({ width: 0, height: 0 });
  const hasLiveFrameRef = useRef(false);
  const latestPendingBlobRef = useRef<Blob | null>(null);
  const decodingRef = useRef(false);
  const fallbackBlobUrlRef = useRef("");
  const inputSequence = useRef(0);
  const paintedBinding = useRef("");
  const mounted = useRef(true);
  const runCommand = useLiveCommand(mounted, setError, setBusy);
  const lastPointer = useRef<{ x: number; y: number } | null>(null);
  const lastClickRef = useRef<{ x: number; y: number; button: number; time: number; count: number } | null>(null);
  const pendingMoveRef = useRef<{
    x: number;
    y: number;
    buttons: number;
    modifiers: number;
    allowAutoTake: boolean;
  } | null>(null);
  const moveRafRef = useRef<number | null>(null);
  const pendingWheelRef = useRef<{
    x: number;
    y: number;
    deltaX: number;
    deltaY: number;
    modifiers: number;
    allowAutoTake: boolean;
  } | null>(null);
  const wheelRafRef = useRef<number | null>(null);
  const hoverInFlightIdRef = useRef<number | null>(null);
  const hoverSafetyTimerRef = useRef<number | null>(null);
  const wheelInFlightIdRef = useRef<number | null>(null);
  const wheelSafetyTimerRef = useRef<number | null>(null);
  const activePressRef = useRef<{
    pointerId: number;
    button: number;
    downX: number;
    downY: number;
    clickCount: number;
    moved: boolean;
  } | null>(null);
  const resizeTimerRef = useRef<number | null>(null);
  const lastSentLayoutRef = useRef<{
    width: number;
    height: number;
    dpr: number;
    mobile: boolean;
  } | null>(null);
  const autoTakePendingRef = useRef(false);
  const bindingRetryCountRef = useRef(0);
  const stateRefreshInFlightRef = useRef(false);
  const stateRequestRef = useRef(0);

  const cssCursor = typeof state.cssCursor === "string" && state.cssCursor ? state.cssCursor : "default";
  const isLoading = state.loading === true;
  const isBrowserStepActive = state.isBrowserStepActive === true;
  const taken = state.lockedBy === "user" && state.controlGeneration != null;
  const bindingId = typeof state.bindingId === "string" ? state.bindingId : "";
  const tabs = Array.isArray(state.tabs) ? state.tabs.map(record) : [];
  const activeTabKey = useMemo(() => {
    const active = tabs.find((tab) => tab.active === true);
    return active ? String(active.tabHandle ?? active.target_id ?? active.id ?? "") : "";
  }, [tabs]);
  useEffect(() => {
    if (activeTabKey) activeTabRef.current?.scrollIntoView?.({ inline: "nearest", block: "nearest" });
  }, [activeTabKey]);
  const manual = record(state.manualHandoff ?? handoff);

  const apply = useCallback((update: RecordValue) => {
    const prevUrl = stateRef.current.url;
    const previous = stateRef.current;
    stateRef.current = {
      ...previous, ...update,
      loading: typeof update.loading === "boolean" ? update.loading : previous.loading,
      cssCursor: typeof update.cssCursor === "string" && update.cssCursor ? update.cssCursor : previous.cssCursor,
      isBrowserStepActive: typeof update.isBrowserStepActive === "boolean" ? update.isBrowserStepActive : previous.isBrowserStepActive,
    };
    setState(stateRef.current);

    if (typeof update.url === "string") {
      const editing =
        typeof document !== "undefined" &&
        addressInputRef.current != null &&
        document.activeElement === addressInputRef.current;
      if (!editing || update.url !== prevUrl) {
        setAddress(update.url);
      }
    }
    const nextChooser = extractFileChooser(update.fileChooser);
    if (nextChooser) {
      setFileChooser(nextChooser);
    }
  }, []);

  const acknowledgePaint = useCallback(() => {
    const current = stateRef.current;
    const currentBinding = typeof current.bindingId === "string" ? current.bindingId : "";
    if (
      currentBinding &&
      paintedBinding.current !== currentBinding &&
      current.previewAcknowledgment === true
    ) {
      paintedBinding.current = currentBinding;
      void api
        .browserCommand(sessionId, "paint", { bindingId: currentBinding, displayed: true })
        .catch(() => {
          paintedBinding.current = "";
        });
    }
  }, [sessionId]);

  const drawImageToCanvas = useCallback(
    (source: CanvasImageSource, width: number, height: number) => {
      const canvas = canvasRef.current;
      if (canvas && width > 0 && height > 0) {
        if (canvas.width !== width) canvas.width = width;
        if (canvas.height !== height) canvas.height = height;
        let ctx: CanvasRenderingContext2D | null = null;
        try {
          ctx = canvas.getContext("2d");
        } catch {
          ctx = null;
        }
        ctx?.drawImage(source, 0, 0);
      }
      if (width > 0 && height > 0) {
        if (frameDimsRef.current.width !== width || frameDimsRef.current.height !== height) {
          frameDimsRef.current = { width, height };
          setFrameDims({ width, height });
        }
      }
      setHasFrame(true);
      acknowledgePaint();
    },
    [acknowledgePaint],
  );

  const enqueueBinaryFrame = useCallback(
    (raw: ArrayBuffer | Blob) => {
      const blob =
        raw instanceof Blob
          ? raw.type
            ? raw
            : new Blob([raw], { type: "image/jpeg" })
          : new Blob([raw], { type: "image/jpeg" });
      hasLiveFrameRef.current = true;

      if (typeof createImageBitmap === "function") {
        latestPendingBlobRef.current = blob;
        if (decodingRef.current) return;
        decodingRef.current = true;
        const drain = async () => {
          try {
            while (mounted.current && latestPendingBlobRef.current) {
              const nextBlob = latestPendingBlobRef.current;
              latestPendingBlobRef.current = null;
              try {
                const bmp = await createImageBitmap(nextBlob);
                if (!mounted.current) {
                  bmp.close();
                  return;
                }
                drawImageToCanvas(bmp, bmp.width, bmp.height);
                bmp.close();
              } catch {
                // Keep previous canvas frame visible if a single frame fails to decode
              }
            }
          } finally {
            decodingRef.current = false;
          }
        };
        void drain();
        return;
      }

      // Clean fallback when createImageBitmap is unavailable (e.g. jsdom / test env)
      setHasFrame(true);
      acknowledgePaint();
      if (typeof URL === "undefined" || typeof URL.createObjectURL !== "function") return;
      const nextUrl = URL.createObjectURL(blob);
      if (fallbackBlobUrlRef.current) {
        URL.revokeObjectURL(fallbackBlobUrlRef.current);
      }
      fallbackBlobUrlRef.current = nextUrl;
      if (typeof Image === "undefined") return;
      const img = new Image();
      const release = () => {
        URL.revokeObjectURL(nextUrl);
        if (fallbackBlobUrlRef.current === nextUrl) fallbackBlobUrlRef.current = "";
      };
      img.onload = () => {
        if (mounted.current && fallbackBlobUrlRef.current === nextUrl) drawImageToCanvas(img, img.naturalWidth, img.naturalHeight);
        release();
      };
      img.onerror = release;
      img.src = nextUrl;
    },
    [drawImageToCanvas, acknowledgePaint],
  );

  const refreshBrowserStateSilently = useCallback(() => {
    if (stateRefreshInFlightRef.current) return;
    stateRefreshInFlightRef.current = true;
    const request = ++stateRequestRef.current;
    const path = `/api/sessions/${encodeURIComponent(sessionId)}/browser/state`;
    void liveRead(path, () => api.json<RecordValue>(path))
      .then((value) => {
        if (mounted.current && stateRequestRef.current === request) {
          apply(value);
        }
      })
      .catch(() => {
        // Silent background recovery — keep previous canvas frame visible
      })
      .finally(() => {
        stateRefreshInFlightRef.current = false;
      });
  }, [sessionId, apply]);

  const sendResize = useCallback(
    (width: number, height: number, dpr: number, mobile: boolean, force = false) => {
      const clampedW = clamp(Math.round(width), 320, 3840);
      const clampedH = clamp(Math.round(height), 240, 2160);
      const clampedDpr = clamp(Number.isFinite(dpr) ? dpr : 1, 1, 2);
      const currentBinding = String(stateRef.current.bindingId ?? "");
      const currentProfile = String(stateRef.current.selectedProfile ?? stateRef.current.profile ?? "private");
      if (
        stateRef.current.owned === false ||
        isExternalProfile(currentProfile) ||
        stateRef.current.connected === false ||
        !currentBinding ||
        currentBinding.includes(":empty:")
      ) {
        return;
      }
      const layout = { width: clampedW, height: clampedH, dpr: clampedDpr, mobile };
      const prev = lastSentLayoutRef.current;
      if (!force && prev && Object.entries(layout).every(([key, value]) => prev[key as keyof typeof prev] === value)) return;
      lastSentLayoutRef.current = layout;
      const ws = socket.current;
      if (ws && ws.readyState === WebSocket.OPEN) {
        ws.send(JSON.stringify({ id: ++inputSequence.current, action: "resize", ...layout }));
      } else if (stateRef.current.connected !== false && stateRef.current.bindingId) {
        void api.browserCommand(sessionId, "layout", layout).catch(() => {
          // Layout fallback is best-effort before WS connects.
        });
      }
    },
    [sessionId],
  );

  const syncLayoutNow = useCallback(
    (force = false, modeOverride?: ViewportMode) => {
      const activeMode = modeOverride ?? viewportModeRef.current;
      const dpr = Math.min(Math.max(window.devicePixelRatio || 1, 1), 2);
      if (activeMode !== "fit") {
        const { width, height, mobile } = VIEWPORT_PRESETS[activeMode];
        sendResize(width, height, dpr, mobile, force);
        return;
      }
      const el = stageRef.current;
      if (!el) return;
      const w = el.clientWidth;
      const h = el.clientHeight;
      if (w > 0 && h > 0) {
        sendResize(w, h, dpr, false, force);
      }
    },
    [sendResize],
  );

  const handleMetaEnvelope = useCallback(
    (data: RecordValue) => {
      const patch: RecordValue = {};
      if (typeof data.bindingId === "string" && data.bindingId) patch.bindingId = data.bindingId;
      if (typeof data.url === "string") patch.url = data.url;
      if (typeof data.title === "string") patch.title = data.title;
      if (typeof data.loading === "boolean") patch.loading = data.loading;
      if (typeof data.width === "number" && typeof data.height === "number" && data.width > 0 && data.height > 0) {
        patch.viewport = { width: data.width, height: data.height };
      }
      if (typeof data.cssCursor === "string" && data.cssCursor) {
        patch.cssCursor = data.cssCursor;
      }
      if (typeof data.isBrowserStepActive === "boolean") {
        patch.isBrowserStepActive = data.isBrowserStepActive;
      }
      if (Object.keys(patch).length > 0) {
        apply(patch);
      }
    },
    [apply],
  );

  const handlePointerEnvelope = useCallback((data: RecordValue) => {
    if ("cursor" in data) {
      setAgentCursor(data.cursor === null ? null : parseAgentCursor(data.cursor));
    } else {
      setAgentCursor(parseAgentCursor(data));
    }
    if (typeof data.isBrowserStepActive === "boolean") {
      apply({ isBrowserStepActive: data.isBrowserStepActive });
    }
  }, [apply]);

  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      if (moveRafRef.current != null) {
        window.cancelAnimationFrame(moveRafRef.current);
        moveRafRef.current = null;
      }
      if (wheelRafRef.current != null) {
        window.cancelAnimationFrame(wheelRafRef.current);
        wheelRafRef.current = null;
      }
      if (hoverSafetyTimerRef.current != null) {
        window.clearTimeout(hoverSafetyTimerRef.current);
        hoverSafetyTimerRef.current = null;
      }
      if (wheelSafetyTimerRef.current != null) {
        window.clearTimeout(wheelSafetyTimerRef.current);
        wheelSafetyTimerRef.current = null;
      }
      if (resizeTimerRef.current != null) {
        window.clearTimeout(resizeTimerRef.current);
        resizeTimerRef.current = null;
      }
      if (fallbackBlobUrlRef.current) {
        URL.revokeObjectURL(fallbackBlobUrlRef.current);
        fallbackBlobUrlRef.current = "";
      }
    };
  }, []);

  // Fetch initial/refreshed browser state (never clears canvas)
  useEffect(() => {
    let cancelled = false;
    const request = ++stateRequestRef.current;
    const path = `/api/sessions/${encodeURIComponent(sessionId)}/browser/state`;
    void liveRead(path, () => api.json<RecordValue>(path))
      .then((value) => {
        if (!cancelled && stateRequestRef.current === request) {
          setError(null);
          apply(value);
        }
      })
      .catch((reason: unknown) => {
        if (!cancelled && stateRequestRef.current === request && !(reason instanceof Error && reason.name === "AbortError")) setError(message(reason));
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, reconnect, liveVersion, apply]);

  const applyEnvelope = useCallback((data: RecordValue) => {
    switch (data.kind) {
      case "meta": handleMetaEnvelope(data); return true;
      case "pointer": handlePointerEnvelope(data); return true;
      case "state": apply(record(data.state)); return true;
      default: return false;
    }
  }, [apply, handleMetaEnvelope, handlePointerEnvelope]);

  // Live frames, metadata and cursor updates use a separate channel from input.
  useEffect(() => reconnectingSocket(
    `/api/sessions/${encodeURIComponent(sessionId)}/browser/live-ws`, liveSocket,
    { message: (event) => readSocketMessage(event, applyEnvelope, enqueueBinaryFrame) },
  ), [sessionId, reconnect, applyEnvelope, enqueueBinaryFrame]);

  useEffect(() => reconnectingSocket(
    `/api/sessions/${encodeURIComponent(sessionId)}/browser/ws`, socket,
    {
      open: () => {
        setConnection("Connected");
        setError(null);
        refreshBrowserStateSilently();
        syncLayoutNow(true);
      },
      error: () => setConnection("Disconnected"),
      close: () => {
        autoTakePendingRef.current = false;
        hoverInFlightIdRef.current = null;
        wheelInFlightIdRef.current = null;
        activePressRef.current = null;
        if (hoverSafetyTimerRef.current != null) {
          window.clearTimeout(hoverSafetyTimerRef.current);
          hoverSafetyTimerRef.current = null;
        }
        if (wheelSafetyTimerRef.current != null) {
          window.clearTimeout(wheelSafetyTimerRef.current);
          wheelSafetyTimerRef.current = null;
        }
        setConnection("Disconnected");
        apply({ lockedBy: null, controlGeneration: null });
      },
      message: (event) => readSocketMessage(event, (data) => {
        if (data.kind === "ack") {
          const ackId = typeof data.id === "number" ? data.id : null;
          if (
            hoverInFlightIdRef.current !== null &&
            (ackId === null || ackId >= hoverInFlightIdRef.current)
          ) {
            hoverInFlightIdRef.current = null;
            if (hoverSafetyTimerRef.current != null) {
              window.clearTimeout(hoverSafetyTimerRef.current);
              hoverSafetyTimerRef.current = null;
            }
            // Dispatch latest coalesced hover point immediately when the previous hover finishes.
            if (pendingMoveRef.current && pendingMoveRef.current.buttons === 0 && !activePressRef.current) {
              const nextHover = pendingMoveRef.current;
              pendingMoveRef.current = null;
              if (moveRafRef.current != null) {
                window.cancelAnimationFrame(moveRafRef.current);
                moveRafRef.current = null;
              }
              const ws = socket.current;
              const current = stateRef.current;
              const isTaken = current.lockedBy === "user" && current.controlGeneration != null;
              if (ws && ws.readyState === WebSocket.OPEN && (isTaken || nextHover.allowAutoTake)) {
                const nextId = ++inputSequence.current;
                hoverInFlightIdRef.current = nextId;
                hoverSafetyTimerRef.current = window.setTimeout(() => {
                  if (hoverInFlightIdRef.current === nextId) {
                    hoverInFlightIdRef.current = null;
                  }
                  hoverSafetyTimerRef.current = null;
                }, 250);
                ws.send(
                  JSON.stringify({
                    id: nextId,
                    action: "move",
                    bindingId: current.bindingId,
                    controlGeneration: current.controlGeneration,
                    ...(nextHover.allowAutoTake && !isTaken ? { autoTake: true } : {}),
                    x: nextHover.x,
                    y: nextHover.y,
                    buttons: 0,
                    modifiers: nextHover.modifiers,
                  }),
                );
              }
            }
          }
          if (
            wheelInFlightIdRef.current !== null &&
            (ackId === null || ackId >= wheelInFlightIdRef.current)
          ) {
            wheelInFlightIdRef.current = null;
            if (wheelSafetyTimerRef.current != null) {
              window.clearTimeout(wheelSafetyTimerRef.current);
              wheelSafetyTimerRef.current = null;
            }
            if (pendingWheelRef.current) {
              const nextWheel = pendingWheelRef.current;
              pendingWheelRef.current = null;
              if (wheelRafRef.current != null) {
                window.cancelAnimationFrame(wheelRafRef.current);
                wheelRafRef.current = null;
              }
              const ws = socket.current;
              const current = stateRef.current;
              const isTaken = current.lockedBy === "user" && current.controlGeneration != null;
              if (ws && ws.readyState === WebSocket.OPEN && (isTaken || nextWheel.allowAutoTake)) {
                const nextId = ++inputSequence.current;
                wheelInFlightIdRef.current = nextId;
                wheelSafetyTimerRef.current = window.setTimeout(() => {
                  if (wheelInFlightIdRef.current === nextId) {
                    wheelInFlightIdRef.current = null;
                  }
                  wheelSafetyTimerRef.current = null;
                }, 250);
                ws.send(
                  JSON.stringify({
                    id: nextId,
                    action: "wheel",
                    bindingId: current.bindingId,
                    controlGeneration: current.controlGeneration,
                    ...(nextWheel.allowAutoTake && !isTaken ? { autoTake: true } : {}),
                    x: nextWheel.x,
                    y: nextWheel.y,
                    deltaX: nextWheel.deltaX,
                    deltaY: nextWheel.deltaY,
                    modifiers: nextWheel.modifiers,
                  }),
                );
              }
            }
          }
          const chooser = extractFileChooser(data.fileChooser);
          if (chooser) setFileChooser(chooser);
          if (typeof data.cssCursor === "string" && data.cssCursor) {
            apply({ cssCursor: data.cssCursor });
          }
          if (
            data.leaseAcquired === true ||
            (autoTakePendingRef.current && data.controlGeneration != null)
          ) {
            autoTakePendingRef.current = false;
            const leasePatch: RecordValue = {
              lockedBy: "user",
              controlGeneration: data.controlGeneration,
            };
            if (typeof data.bindingId === "string" && data.bindingId) {
              leasePatch.bindingId = data.bindingId;
            }
            apply(leasePatch);
          } else if (data.ok === true && data.controlGeneration != null && stateRef.current.lockedBy === "user") {
            apply({ controlGeneration: data.controlGeneration });
          }
          if (data.ok === false) {
            autoTakePendingRef.current = false;
            const errText = String(data.error ?? data.message ?? "");
            if (isTransientBindingError(errText)) {
              bindingRetryCountRef.current += 1;
              refreshBrowserStateSilently();
              if (bindingRetryCountRef.current >= 3) {
                setError(errText);
              }
            } else if (/browser control changed|take control/i.test(errText)) {
              refreshBrowserStateSilently();
              setError(errText);
            } else if (errText) {
              setError(errText);
            }
          } else if (data.ok === true) {
            bindingRetryCountRef.current = 0;
            setError(null);
          }
          return;
        }

        if (applyEnvelope(data)) return;

        // Legacy protocol messages (never touch state on bare ack/unknown payloads)
        if (data.error) {
          const errText = String(data.error);
          if (isTransientBindingError(errText)) {
            refreshBrowserStateSilently();
          } else {
            setError(errText);
          }
          return;
        }
        const legacyType = data.type;
        if (legacyType === "handoff") {
          apply({ manualHandoff: data.handoff ?? data.data ?? data });
        } else if (legacyType === "tabs") {
          apply({ tabs: data.tabs ?? record(data.data).tabs });
        } else if (legacyType === "url") {
          apply({ url: data.url ?? record(data.data).url });
        } else if (legacyType === "metadata") {
          apply({ ...record(data.data), ...record(data.metadata) });
        }
      }, enqueueBinaryFrame),
    },
  ), [sessionId, reconnect, apply, applyEnvelope, enqueueBinaryFrame, refreshBrowserStateSilently, syncLayoutNow]);


  // ResizeObserver for Fit Panel dynamic edge-to-edge viewport sync
  useEffect(() => {
    const el = stageRef.current;
    if (!el || typeof ResizeObserver === "undefined") return;

    const scheduleResize = (width: number, height: number) => {
      if (viewportModeRef.current !== "fit") return;
      if (width <= 0 || height <= 0) return;
      if (resizeTimerRef.current != null) {
        window.clearTimeout(resizeTimerRef.current);
      }
      resizeTimerRef.current = window.setTimeout(() => {
        resizeTimerRef.current = null;
        if (viewportModeRef.current !== "fit") return;
        const dpr = Math.min(Math.max(window.devicePixelRatio || 1, 1), 2);
        sendResize(width, height, dpr, false);
      }, 120);
    };

    const observer = new ResizeObserver((entries) => {
      const entry = entries[entries.length - 1];
      const w = entry?.contentRect?.width ?? el.clientWidth;
      const h = entry?.contentRect?.height ?? el.clientHeight;
      if (w > 0 && h > 0) {
        setStageDims((prev) => (prev.width === Math.round(w) && prev.height === Math.round(h) ? prev : { width: Math.round(w), height: Math.round(h) }));
      }
      scheduleResize(w, h);
    });
    observer.observe(el);
    if (el.clientWidth > 0 && el.clientHeight > 0) {
      setStageDims({ width: el.clientWidth, height: el.clientHeight });
    }

    return () => {
      observer.disconnect();
      if (resizeTimerRef.current != null) {
        window.clearTimeout(resizeTimerRef.current);
        resizeTimerRef.current = null;
      }
    };
  }, [sendResize]);

  // Renew user control lease while user is in control
  useEffect(() => {
    if (!taken || busy) return;
    let valid = true;
    let renewing = false;
    const renew = async () => {
      const current = stateRef.current;
      const currentBinding = typeof current.bindingId === "string" ? current.bindingId : "";
      if (renewing || !currentBinding || current.lockedBy !== "user" || current.controlGeneration == null) return;
      renewing = true;
      try {
        const result = await api.browserCommand(sessionId, "lease", {
          action: "renew",
          bindingId: currentBinding,
          controlGeneration: current.controlGeneration,
        });
        if (valid && stateRef.current.lockedBy === "user") {
          apply({
            lockedBy: result.lockedBy ?? "user",
            controlGeneration: result.controlGeneration ?? stateRef.current.controlGeneration,
          });
        }
      } catch (reason) {
        if (valid) {
          const errText = message(reason);
          if (/browser control (changed|expired)/i.test(errText)) {
            refreshBrowserStateSilently();
          } else {
            setError(errText);
          }
        }
      } finally {
        renewing = false;
      }
    };
    const timer = window.setInterval(() => void renew(), 15_000);
    const visible = () => {
      if (document.visibilityState === "visible") void renew();
    };
    document.addEventListener("visibilitychange", visible);
    return () => {
      valid = false;
      window.clearInterval(timer);
      document.removeEventListener("visibilitychange", visible);
    };
  }, [sessionId, taken, busy, apply, refreshBrowserStateSilently]);

  const frameObj = record(state.frame);
  const hasPage = Boolean(
    (typeof frameObj.url === "string" && frameObj.url.length > 0) ||
      tabs.length > 0 ||
      (typeof state.url === "string" && state.url.length > 0) ||
      state.viewport != null ||
      record(state.screencast).available === true,
  );
  const hasVisualBinding = Boolean(
    bindingId && !bindingId.includes(":empty:") && state.connected !== false && hasPage,
  );
  const frameBaseUrl = !hasVisualBinding
    ? ""
    : typeof frameObj.url === "string" && frameObj.url
      ? frameObj.url
      : `/api/sessions/${encodeURIComponent(sessionId)}/browser/frame?binding=${encodeURIComponent(bindingId)}`;
  const snapshotUrl = frameBaseUrl
    ? `${frameBaseUrl}${frameBaseUrl.includes("?") ? "&" : "?"}v=${String(state.frameVersion ?? 0)}_${liveVersion}_${reconnect}`
    : "";

  // Graceful fallback: paint snapshotUrl onto the canvas ONLY if live-ws has never delivered a frame
  useEffect(() => {
    if (!hasVisualBinding || !snapshotUrl || hasLiveFrameRef.current) return;
    if (typeof Image === "undefined") return;
    let cancelled = false;
    const img = new Image();
    img.onload = () => {
      if (cancelled || !mounted.current || hasLiveFrameRef.current) return;
      drawImageToCanvas(img, img.naturalWidth, img.naturalHeight);
    };
    img.src = snapshotUrl;
    return () => {
      cancelled = true;
    };
  }, [hasVisualBinding, snapshotUrl, drawImageToCanvas]);

  function command(endpoint: string, body: RecordValue = {}, recoverControl = false) {
    const send = () => api.browserCommand(sessionId, endpoint, {
      bindingId: stateRef.current.bindingId,
      controlGeneration: stateRef.current.controlGeneration,
      ...body,
    });
    return runCommand(async () => {
      const result = await send();
      if (mounted.current) apply(result);
      if (endpoint === "lease" && (body.action === "return" || body.action === "defer-handoff")) {
        useAppStore.setState((s) => {
          const existing = s.runsById[sessionId];
          return existing?.browserHandoff
            ? { runsById: { ...s.runsById, [sessionId]: { ...existing, browserHandoff: null } } }
            : {};
        });
      }
    }, true, async (reason) => {
      const errText = message(reason);
      if (recoverControl && /take control before sending input/i.test(errText) && !isBrowserStepActive) {
        try {
          const lease = await api.browserCommand(sessionId, "lease", {
            action: "take", bindingId: stateRef.current.bindingId,
          });
          if (!mounted.current) return;
          apply(lease);
          const retried = await send();
          if (mounted.current) apply(retried);
        } catch (retryErr) {
          if (mounted.current) setError(message(retryErr));
        }
        return;
      }
      if (recoverControl && body.action === "stop" && /unsupported browser action/i.test(errText)) return;
      if (isTransientBindingError(errText)) refreshBrowserStateSilently();
      else setError(errText);
    });
  }

  const browserAction = (body: RecordValue) => command("action", body, true);

  function sendWsInput(action: string, body: RecordValue = {}, allowAutoTake = false): number | null {
    const current = stateRef.current;
    const isTaken = current.lockedBy === "user" && current.controlGeneration != null;
    if (!isTaken && !allowAutoTake) return null;
    const ws = socket.current;
    if (!ws || ws.readyState !== WebSocket.OPEN) {
      if (isTaken) setError("Reconnect before sending browser input.");
      return null;
    }
    const id = ++inputSequence.current;
    ws.send(
      JSON.stringify({
        id,
        action,
        bindingId: current.bindingId,
        controlGeneration: current.controlGeneration,
        ...(allowAutoTake && !isTaken ? { autoTake: true } : {}),
        ...body,
      }),
    );
    return id;
  }

  function coordinates(event: { clientX: number; clientY: number }) {
    const el = canvasRef.current;
    if (!el) return null;
    const rect = el.getBoundingClientRect();
    const viewport = record(stateRef.current.viewport);
    return framePoint(event, el,
      Number(viewport.width) || frameDimsRef.current.width || el.width || rect.width,
      Number(viewport.height) || frameDimsRef.current.height || el.height || rect.height, true);
  }

  function armHoverGate(id: number) {
    hoverInFlightIdRef.current = id;
    if (hoverSafetyTimerRef.current != null) {
      window.clearTimeout(hoverSafetyTimerRef.current);
    }
    hoverSafetyTimerRef.current = window.setTimeout(() => {
      if (hoverInFlightIdRef.current === id) {
        hoverInFlightIdRef.current = null;
      }
      hoverSafetyTimerRef.current = null;
    }, 250);
  }

  function armWheelGate(id: number) {
    wheelInFlightIdRef.current = id;
    if (wheelSafetyTimerRef.current != null) {
      window.clearTimeout(wheelSafetyTimerRef.current);
    }
    wheelSafetyTimerRef.current = window.setTimeout(() => {
      if (wheelInFlightIdRef.current === id) {
        wheelInFlightIdRef.current = null;
      }
      wheelSafetyTimerRef.current = null;
    }, 250);
  }

  function flushPendingMove(dispatch = false) {
    if (moveRafRef.current != null) {
      window.cancelAnimationFrame(moveRafRef.current);
      moveRafRef.current = null;
    }
    const next = pendingMoveRef.current;
    pendingMoveRef.current = null;
    if (dispatch && next) {
      const id = sendWsInput(
        "move",
        {
          x: next.x,
          y: next.y,
          buttons: next.buttons,
          modifiers: next.modifiers,
        },
        next.allowAutoTake,
      );
      if (id !== null && next.buttons === 0) {
        armHoverGate(id);
      }
    }
  }

  function handlePointerDown(event: PointerEvent<HTMLCanvasElement>) {
    const canAutoTake = !taken && !isBrowserStepActive && hasVisualBinding;
    if (!taken && !canAutoTake) return;
    event.preventDefault();
    // Clicks preempt any queued hover move so clicks never wait behind stale mouse moves.
    flushPendingMove(false);
    const point = coordinates(event);
    if (!point) return;
    lastPointer.current = point;
    event.currentTarget.focus();
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // jsdom does not implement pointer capture
    }
    const now = Date.now();
    const prevClick = lastClickRef.current;
    const isMultiClick =
      prevClick != null &&
      prevClick.button === event.button &&
      now - prevClick.time <= 500 &&
      Math.hypot(point.x - prevClick.x, point.y - prevClick.y) <= 10;
    const clickCount = event.detail > 1
      ? clamp(event.detail, 1, 3)
      : isMultiClick
        ? clamp(prevClick.count + 1, 1, 3)
        : 1;
    lastClickRef.current = { x: point.x, y: point.y, button: event.button, time: now, count: clickCount };
    activePressRef.current = {
      pointerId: event.pointerId,
      button: event.button,
      downX: point.x,
      downY: point.y,
      clickCount,
      moved: false,
    };
    if (canAutoTake) {
      autoTakePendingRef.current = true;
    }
    sendWsInput(
      "mousedown",
      pointerInput(point, event, clickCount),
      canAutoTake,
    );
  }

  function handlePointerUp(event: PointerEvent<HTMLCanvasElement>) {
    const allowAutoTake = !taken && autoTakePendingRef.current;
    if (!taken && !allowAutoTake) return;
    const press = activePressRef.current;
    if (event.type === "lostpointercapture" && !press) return;
    event.preventDefault();
    // Only flush a pending drag move if the pointer actually moved during the press;
    // clean clicks skip injecting an extra move round-trip before mouseup.
    flushPendingMove(Boolean(press?.moved));
    activePressRef.current = null;
    const point = coordinates(event) ?? lastPointer.current;
    lastPointer.current = null;
    if (point) {
      const clickCount =
        press?.button === event.button
          ? press.clickCount
          : lastClickRef.current?.button === event.button
            ? lastClickRef.current.count
            : 1;
      sendWsInput(
        "mouseup",
        pointerInput(point, event, clickCount),
        allowAutoTake,
      );
    }
    try {
      if (event.currentTarget.hasPointerCapture(event.pointerId)) {
        event.currentTarget.releasePointerCapture(event.pointerId);
      }
    } catch {
      // jsdom does not implement pointer capture
    }
  }

  function handlePointerMove(event: PointerEvent<HTMLCanvasElement>) {
    const allowAutoTake = !taken && autoTakePendingRef.current;
    if (!taken && !allowAutoTake) return;
    const point = coordinates(event);
    if (!point) return;
    lastPointer.current = point;
    const press = activePressRef.current;
    // Catch missed pointerup if OS released button while outside the element.
    if (press && event.buttons === 0) {
      activePressRef.current = null;
      flushPendingMove(false);
      sendWsInput(
        "mouseup",
        {
          ...point,
          button: press.button === 2 ? "right" : press.button === 1 ? "middle" : "left",
          clickCount: press.clickCount,
          modifiers: eventModifiers(event),
        },
        allowAutoTake,
      );
    } else if (press && !press.moved && Math.hypot(point.x - press.downX, point.y - press.downY) > 2) {
      press.moved = true;
    }
    const isHover = event.buttons === 0;
    pendingMoveRef.current = {
      ...point,
      buttons: event.buttons,
      modifiers: eventModifiers(event),
      allowAutoTake,
    };
    // Keep at most 1 hover move in flight (Antigravity single-slot hover coalescer):
    // newer hover positions overwrite pendingMoveRef until the current ack returns.
    if (isHover && hoverInFlightIdRef.current !== null) {
      return;
    }
    if (moveRafRef.current == null) {
      moveRafRef.current = window.requestAnimationFrame(() => {
        moveRafRef.current = null;
        const next = pendingMoveRef.current;
        if (!next) return;
        if (next.buttons === 0 && hoverInFlightIdRef.current !== null) {
          return;
        }
        pendingMoveRef.current = null;
        const id = sendWsInput(
          "move",
          {
            x: next.x,
            y: next.y,
            buttons: next.buttons,
            modifiers: next.modifiers,
          },
          next.allowAutoTake,
        );
        if (id !== null && next.buttons === 0) {
          armHoverGate(id);
        }
      });
    }
  }

  // Native non-passive wheel listener: prevents page bounce, auto-takes on scroll, and coalesces deltas.
  useEffect(() => {
    const canvas = canvasRef.current;
    if (!canvas) return;
    const onNativeWheel = (event: globalThis.WheelEvent) => {
      const current = stateRef.current;
      const isTaken = current.lockedBy === "user" && current.controlGeneration != null;
      const stepActive = current.isBrowserStepActive === true;
      const currentBinding = typeof current.bindingId === "string" ? current.bindingId : "";
      const visualReady = Boolean(currentBinding && !currentBinding.includes(":empty:") && current.connected !== false);
      const canAutoTake = !isTaken && !stepActive && visualReady;
      if (!isTaken && !canAutoTake) return;
      event.preventDefault();
      const point = coordinates(event);
      if (!point) return;
      const scale = event.deltaMode === 1 ? 40 : event.deltaMode === 2 ? 800 : 1;
      const dx = event.deltaX * scale;
      const dy = event.deltaY * scale;
      if (dx === 0 && dy === 0) return;
      if (canAutoTake) {
        autoTakePendingRef.current = true;
      }
      const modifiers = eventModifiers(event);
      const prev = pendingWheelRef.current;
      pendingWheelRef.current = prev
        ? {
            x: point.x,
            y: point.y,
            deltaX: prev.deltaX + dx,
            deltaY: prev.deltaY + dy,
            modifiers,
            allowAutoTake: prev.allowAutoTake || canAutoTake,
          }
        : { x: point.x, y: point.y, deltaX: dx, deltaY: dy, modifiers, allowAutoTake: canAutoTake };
      // While a wheel command is in flight, keep accumulating deltas so trackpad bursts stay lag-free.
      if (wheelInFlightIdRef.current !== null) {
        return;
      }
      if (wheelRafRef.current == null) {
        wheelRafRef.current = window.requestAnimationFrame(() => {
          wheelRafRef.current = null;
          if (wheelInFlightIdRef.current !== null) return;
          const next = pendingWheelRef.current;
          pendingWheelRef.current = null;
          if (!next) return;
          const id = sendWsInput(
            "wheel",
            {
              x: next.x,
              y: next.y,
              deltaX: next.deltaX,
              deltaY: next.deltaY,
              modifiers: next.modifiers,
            },
            next.allowAutoTake,
          );
          if (id !== null) {
            armWheelGate(id);
          }
        });
      }
    };
    canvas.addEventListener("wheel", onNativeWheel, { passive: false });
    return () => {
      canvas.removeEventListener("wheel", onNativeWheel);
    };
  }, [sessionId]);

  function handleKeyDown(event: KeyboardEvent<HTMLCanvasElement>) {
    if (!acceptsKey(event, taken)) return;
    const input = keyInput(event);
    sendWsInput(input.text !== undefined ? "type" : "press", input);
  }

  function handleKeyUp(event: KeyboardEvent<HTMLCanvasElement>) {
    if (!acceptsKey(event, taken)) return;
    if (event.key === "Tab") event.preventDefault();
    event.stopPropagation();
    sendWsInput("keyup", { key: formatKeyCombo(event) });
  }

  async function handleFileChooserChange(event: ChangeEvent<HTMLInputElement>) {
    const files = event.target.files ? Array.from(event.target.files) : [];
    event.target.value = "";
    if (!files.length || !fileChooser) return;
    const chooserId = String(fileChooser.chooserId ?? fileChooser.chooser_id ?? fileChooser.id ?? "");
    if (!chooserId) return;
    setUploadingFiles(true);
    setError(null);
    try {
      const selection = {
        bindingId: String(stateRef.current.bindingId ?? ""),
        controlGeneration: Number(stateRef.current.controlGeneration ?? 0),
        chooserId,
        files: files.map((file) => ({ name: file.name, size: file.size })),
      };
      const response = await fetch(
        `/api/sessions/${encodeURIComponent(sessionId)}/browser/attach-files`,
        {
          method: "POST",
          credentials: "same-origin",
          headers: {
            "Content-Type": "application/octet-stream",
            "X-Kageha-File-Selection": encodeURIComponent(JSON.stringify(selection)),
          },
          body: new Blob(files, { type: "application/octet-stream" }),
        },
      );
      if (!response.ok) {
        const errText = await response.text().catch(() => "");
        throw new Error(errText || `File upload failed (${response.status})`);
      }
      if (mounted.current) {
        setFileChooser(null);
      }
    } catch (reason) {
      if (mounted.current) setError(message(reason));
    } finally {
      if (mounted.current) setUploadingFiles(false);
    }
  }

  function selectViewportMode(next: ViewportMode) {
    setViewportMode(next);
    viewportModeRef.current = next;
    setMenuOpen(false);
    if (resizeTimerRef.current != null) {
      window.clearTimeout(resizeTimerRef.current);
      resizeTimerRef.current = null;
    }
    syncLayoutNow(true, next);
  }

  const profileOptions = useMemo(() => {
    const discovered = Array.isArray(state.discoveredBrowsers) ? state.discoveredBrowsers.map(record) : [];
    const available = Array.isArray(state.availableProfiles) ? state.availableProfiles : [];
    const candidates = [
      { id: "private", name: "Private browser" },
      ...discovered.map((browser) => ({
        id: typeof browser.id === "string" ? browser.id : "",
        name: typeof browser.name === "string" ? browser.name : "",
      })),
      ...available.map((id) => ({ id: typeof id === "string" ? id : "", name: "" })),
    ];
    const seen = new Set<string>();
    return candidates.filter(({ id }) => {
      if (!id || seen.has(id)) return false;
      seen.add(id);
      return true;
    }).map(({ id, name }) => ({ id, name: name || formatProfileName(id) }));
  }, [state.discoveredBrowsers, state.availableProfiles]);

  const activeProfile =
    (typeof state.selectedProfile === "string" && state.selectedProfile) ||
    (typeof state.profile === "string" && state.profile) ||
    "private";

  const externalProfile = isExternalProfile(activeProfile);
  const showTabStrip = state.connected === true || tabs.length > 0 || hasVisualBinding;
  const showStage = hasVisualBinding || hasFrame;
  const agentHighlight = !taken && (isBrowserStepActive || Boolean(agentCursor?.active));
  const externalHref = safeExternalHttpUrl(address || (typeof state.url === "string" ? state.url : ""));
  const isHttps = Boolean(externalHref && externalHref.startsWith("https://"));
  const canNavigate = !busy && (taken || (hasVisualBinding && !isBrowserStepActive));
  const viewportRecord = record(state.viewport);
  const fallbackCursorW = Number(viewportRecord.width) || frameDims.width || 1280;
  const fallbackCursorH = Number(viewportRecord.height) || frameDims.height || 800;
  const activeProfileLabel =
    profileOptions.find((p) => p.id === activeProfile)?.name ?? formatProfileName(activeProfile);

  // Preserve exact aspect ratio for external browsers (whose native window isn't resized to the panel)
  // and for Desktop/Mobile viewport presets, so the canvas never stretches or distorts click coordinates.
  const preserveAspect = externalProfile || state.owned === false || viewportMode !== "fit";
  const fittedFrameStyle = useMemo(() => {
    if (!showStage || !preserveAspect) return undefined;
    const srcW = viewportMode !== "fit" ? VIEWPORT_PRESETS[viewportMode].width : fallbackCursorW;
    const srcH = viewportMode !== "fit" ? VIEWPORT_PRESETS[viewportMode].height : fallbackCursorH;
    if (stageDims.width > 0 && stageDims.height > 0 && srcW > 0 && srcH > 0) {
      const pad = viewportMode !== "fit" ? 16 : 8;
      const availW = Math.max(160, stageDims.width - pad);
      const availH = Math.max(120, stageDims.height - pad);
      const scale = Math.min(availW / srcW, availH / srcH);
      return {
        width: `${Math.max(1, Math.floor(srcW * scale))}px`,
        height: `${Math.max(1, Math.floor(srcH * scale))}px`,
      };
    }
    return {
      aspectRatio: `${srcW} / ${srcH}`,
      height: viewportMode === "mobile" ? "calc(100% - 16px)" : undefined,
      width: viewportMode === "desktop" ? "calc(100% - 16px)" : "100%",
    };
  }, [showStage, preserveAspect, viewportMode, fallbackCursorW, fallbackCursorH, stageDims.width, stageDims.height]);

  return <section aria-label="Live browser" className="flex h-full min-h-0 min-w-0 flex-col overflow-hidden bg-[var(--bg)]">
    {/* Row 1: Browser Tab Strip (fused seamlessly into the omnibar below) */}
    {showTabStrip && <div aria-label="Browser tabs"
      className="flex h-8.5 shrink-0 min-w-0 items-end justify-between gap-1 bg-[var(--bg)] px-2 pt-1.5">
      <div className="no-scrollbar flex min-w-0 flex-1 items-end gap-0.5 overflow-x-auto">
        {tabs.map((tab, index) => {
          const handle = tab.tabHandle ?? tab.target_id ?? tab.id;
          const label = tabDisplayTitle(tab, index);
          const active = tab.active === true;
          const tabHandoff = tab.handoff && typeof tab.handoff === "object" ? record(tab.handoff) : null;
          const tabWorker = tab.worker && typeof tab.worker === "object" ? record(tab.worker) : null;
          const waitingHandoff = Boolean(tabHandoff && (tabHandoff.state === "waiting" || tabHandoff.state === "taken"));
          const workerActive = Boolean(tabWorker?.active === true);
          const tabTitle = [
            tabWorker?.label ? String(tabWorker.label) : null,
            waitingHandoff && tabHandoff?.reason ? `Needs your input: ${String(tabHandoff.reason)}` : null,
            String(tab.url ?? label),
          ].filter(Boolean).join(" · ");
          return <div key={String(handle ?? index)} ref={active ? activeTabRef : undefined}
            className={`group flex h-7 max-w-44 min-w-0 shrink-0 items-center gap-1.5 px-2.5 text-xs transition ${
              active
                ? "rounded-t-lg border-x border-t border-[var(--border)] bg-[var(--bg-subtle)] font-medium text-[var(--text)]"
                : "mb-0.5 h-6 rounded-md text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text-secondary)]"
            }`}>
            {waitingHandoff
              ? <span aria-label="Waiting for input" className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-[var(--warning)]" />
              : workerActive
                ? <span aria-label="Worker running" className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-[var(--accent)]" />
                : <Globe size={11} className={`shrink-0 ${active ? "text-[var(--accent)]" : "opacity-60"}`} />}
            <button type="button" aria-pressed={active} disabled={busy || !handle}
              onClick={() => void command("action", { action: "tab_select", tabHandle: handle })}
              title={tabTitle} className="min-w-0 flex-1 truncate text-left outline-none">
              {label}
            </button>
            {handle != null && <button type="button" aria-label={`Close ${label}`} title="Close tab" disabled={busy}
              onClick={(event) => {
                event.stopPropagation();
                void browserAction({ action: "tab_close", tabHandle: handle });
              }}
              className={`flex h-4 w-4 shrink-0 items-center justify-center rounded-full text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-30 ${
                active ? "opacity-75 hover:opacity-100" : "opacity-0 group-hover:opacity-80 hover:opacity-100"
              }`}>
              <X size={10} />
            </button>}
          </div>;
        })}
        <button type="button" aria-label="New tab" title="New tab" disabled={busy}
          onClick={() => void browserAction({ action: "tab_new" })}
          className="mb-1 ml-0.5 flex h-5.5 w-5.5 shrink-0 items-center justify-center rounded-full text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-35">
          <Plus size={12} />
        </button>
      </div>
      {tabs.length > 3 && (
        <Popover.Root open={tabsMenuOpen} onOpenChange={setTabsMenuOpen}>
          <Popover.Trigger asChild>
            <button type="button" aria-label={`All browser tabs (${tabs.length})`} title="Switch browser tab"
              className="mb-1 inline-flex h-5.5 shrink-0 items-center gap-0.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-1.5 text-[11px] font-medium tabular-nums text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
              <span>{tabs.length}</span><ChevronDown size={10} />
            </button>
          </Popover.Trigger>
          <Popover.Portal>
            <Popover.Content align="end" sideOffset={6} className="z-50 max-h-72 w-64 overflow-y-auto rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] p-1 shadow-xl">
              <p className="px-2 py-1 text-xs text-[var(--text-muted)]">Open tabs ({tabs.length})</p>
              {tabs.map((tab, index) => {
                const handle = tab.tabHandle ?? tab.target_id ?? tab.id;
                const label = tabDisplayTitle(tab, index);
                const active = tab.active === true;
                const tabHandoff = tab.handoff && typeof tab.handoff === "object" ? record(tab.handoff) : null;
                const tabWorker = tab.worker && typeof tab.worker === "object" ? record(tab.worker) : null;
                const waitingHandoff = Boolean(tabHandoff && (tabHandoff.state === "waiting" || tabHandoff.state === "taken"));
                const workerActive = Boolean(tabWorker?.active === true);
                return (
                  <LiveOption key={String(handle ?? index)} selected={active} disabled={busy || !handle}
                    onClick={() => { setTabsMenuOpen(false); void command("action", { action: "tab_select", tabHandle: handle }); }}>
                    {waitingHandoff
                      ? <span className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-[var(--warning)]" />
                      : workerActive
                        ? <span className="h-2 w-2 shrink-0 animate-pulse rounded-full bg-[var(--accent)]" />
                        : <Globe size={11} className="shrink-0 opacity-70" />}
                    <span className="min-w-0 flex-1 truncate">{label}</span>
                    {active && <Check size={12} className="shrink-0" />}
                  </LiveOption>
                );
              })}
            </Popover.Content>
          </Popover.Portal>
        </Popover.Root>
      )}
      <span
        title={`Active browser: ${activeProfileLabel}`}
        className="mb-1 inline-flex shrink-0 items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--surface)] px-2 py-0.5 text-[11px] font-medium text-[var(--text-secondary)]"
      >
        <span className={`h-1.5 w-1.5 rounded-full ${state.connected !== false ? "bg-[var(--success)]" : "bg-[var(--text-muted)]"}`} />
        <span className="max-w-24 truncate">{activeProfileLabel}</span>
      </span>
    </div>}

    {/* Row 2: Clean Browser Navigation Bar & Pill Omnibar */}
    <form className="flex h-10 shrink-0 min-w-0 items-center gap-1 border-b border-[var(--border)] bg-[var(--bg-subtle)] px-2"
      onSubmit={(event) => {
        event.preventDefault();
        const value = address.trim();
        if (value) {
          void browserAction({
            action: "navigate",
            url: /^[a-z][a-z\d+.-]*:/i.test(value) ? value : `https://${value}`,
          });
        }
      }}>
      <div className="flex shrink-0 items-center gap-0.5">
        <IconButton label="Back" title="Back" disabled={!canNavigate} className={`${iconBtn} rounded-full`} onClick={() => void browserAction({ action: "back" })}><ArrowLeft size={13} /></IconButton>
        <IconButton label="Forward" title="Forward" disabled={!canNavigate} className={`${iconBtn} rounded-full`} onClick={() => void browserAction({ action: "forward" })}><ArrowRight size={13} /></IconButton>
        <IconButton label={isLoading ? "Stop loading" : "Reload"} disabled={!canNavigate} className={`${iconBtn} rounded-full`}
          onClick={() => void browserAction({ action: isLoading ? "stop" : "reload" })}>
          {isLoading ? <X size={13} /> : <RotateCw size={12.5} />}
        </IconButton>
      </div>

      {/* True pill omnibar — w-0 min-w-0 flex-1 ensures right controls NEVER clip */}
      <div className="mx-0.5 flex h-7 min-w-0 flex-1 items-center gap-1.5 rounded-full border border-[var(--border)] bg-[var(--bg)] px-2.5 transition focus-within:border-[var(--accent)]/60 focus-within:ring-2 focus-within:ring-[var(--accent)]/15">
        {isHttps ? <Lock size={11} className="shrink-0 text-[var(--success)]" /> : <Globe size={11} className="shrink-0 text-[var(--text-muted)]" />}
        <input ref={addressInputRef} aria-label="Browser address" placeholder="Search or enter URL…" value={address}
          onChange={(event) => setAddress(event.target.value)} disabled={!canNavigate}
          className="w-0 min-w-0 flex-1 bg-transparent text-[13px] text-[var(--text)] outline-none placeholder:text-[var(--text-muted)] disabled:text-[var(--text-secondary)]" />
      </div>

      <div className="flex shrink-0 items-center gap-1">
        {(taken || hasVisualBinding) && <button type="button" disabled={busy || (!taken && connection !== "Connected")}
          onClick={() => void command("lease", { action: taken ? "return" : "take", ...(manual.id ? { handoffId: manual.id } : {}) })}
          className={`inline-flex h-7 shrink-0 items-center gap-1 whitespace-nowrap rounded-full px-2.5 text-xs font-medium transition disabled:opacity-40 ${
            taken
              ? "bg-[var(--accent)] text-[var(--bg)] hover:brightness-110"
              : "border border-[var(--border)] bg-[var(--surface)] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"
          }`}>
          <Hand size={12} />{taken ? "Hand Back" : "Take Over"}
        </button>}

        <IconButton label="Reconnect browser" title="Reconnect" disabled={busy} className={`${iconBtn} rounded-full`}
          onClick={() => {
            setError(null);
            setReconnect((value) => value + 1);
          }}><RefreshCw size={12} /></IconButton>

        <Popover.Root open={menuOpen} onOpenChange={setMenuOpen}>
          <Popover.Trigger asChild>
            <button type="button" aria-label="Browser options" className={`${iconBtn} rounded-full`}><MoreHorizontal size={13} /></button>
          </Popover.Trigger>
          <Popover.Portal>
            <Popover.Content align="end" sideOffset={6} className="z-50 w-52 rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] p-1 shadow-xl">
              <p className="px-2 py-1 text-xs text-[var(--text-muted)]">Viewport</p>
              {([
                { id: "fit", label: "Fit Panel", Icon: Maximize2 },
                { id: "desktop", label: VIEWPORT_PRESETS.desktop.label, Icon: Monitor },
                { id: "mobile", label: VIEWPORT_PRESETS.mobile.label, Icon: Smartphone },
              ] as const).map(({ id, label, Icon }) => (
                <LiveOption key={id} selected={viewportMode === id} onClick={() => selectViewportMode(id)}>
                  <Icon size={13} />{label}
                </LiveOption>
              ))}
              {profileOptions.length > 1 && <p className="px-2 py-1 text-xs text-[var(--text-muted)]">Browser profile</p>}
              {profileOptions.length > 1 && profileOptions.map((profile) => (
                <LiveOption key={profile.id} selected={activeProfile === profile.id} disabled={busy} onClick={() => {
                  setMenuOpen(false);
                  void command("promote", { target: `profile:${profile.id}`, consent: true });
                }}>{profile.name}</LiveOption>
              ))}
              {externalHref && (
                <>
                  <p className="mt-1 border-t border-[var(--border)] px-2 pt-1.5 pb-1 text-xs text-[var(--text-muted)]">Page</p>
                  <LiveOption selected={false} onClick={() => {
                    void navigator.clipboard?.writeText(externalHref).catch(() => {});
                    setCopiedUrl(true);
                    window.setTimeout(() => { if (mounted.current) setCopiedUrl(false); }, 1500);
                  }}>
                    {copiedUrl ? <Check size={13} className="text-[var(--success)]" /> : <Copy size={13} />}
                    {copiedUrl ? "Copied URL" : "Copy URL"}
                  </LiveOption>
                  <LiveOption selected={false} onClick={() => {
                    setMenuOpen(false);
                    if (externalProfile) void command("action", { action: "open_in_tab" });
                    else window.open(externalHref, "_blank", "noopener,noreferrer");
                  }}>
                    <ExternalLink size={13} />
                    {externalProfile ? `Switch to ${activeProfile} tab` : "Open in browser tab"}
                  </LiveOption>
                </>
              )}
            </Popover.Content>
          </Popover.Portal>
        </Popover.Root>
      </div>
    </form>

    {/* Slim 2px loading progress bar pinned beneath the URL bar */}
    {isLoading && <div aria-label="Page loading" className="relative h-0.5 w-full shrink-0 overflow-hidden bg-[var(--accent-soft)]">
      <div className="kageha-loading-bar h-full w-1/3 rounded-full bg-[var(--accent)]" />
    </div>}

    {/* Hidden native file input + inline chooser bar */}
    <input ref={fileChooserInputRef} type="file" multiple={Boolean(fileChooser?.multiple)} className="hidden"
      onChange={(event) => void handleFileChooserChange(event)} />
    {fileChooser && <div className="flex shrink-0 items-center justify-between gap-2 border-b border-[var(--accent)]/25 bg-[var(--accent-soft)] px-3 py-1.5 text-xs text-[var(--text)]">
      <div className="flex items-center gap-1.5">
        <Upload size={12} className="shrink-0 text-[var(--accent)]" />
        <span>
          {fileChooser.multiple
            ? "Page requested file uploads"
            : "Page requested a file upload"}
        </span>
      </div>
      <div className="flex items-center gap-1.5">
        <button type="button" disabled={uploadingFiles} onClick={() => fileChooserInputRef.current?.click()}
          className="rounded-md bg-[var(--accent)] px-2.5 py-0.5 text-[13px] font-medium text-[var(--bg)] transition hover:brightness-110 disabled:opacity-50">
          {uploadingFiles ? "Uploading…" : "Choose file"}
        </button>
        <button type="button" aria-label="Dismiss file chooser" onClick={() => setFileChooser(null)}
          className="rounded p-0.5 text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
          <X size={12} />
        </button>
      </div>
    </div>}

    {/* Slim Antigravity-style control / handoff status strip */}
    {(taken || Boolean(manual.reason || manual.label)) && (
      <div className={`flex shrink-0 items-center justify-between gap-2 border-b px-3 py-1.5 text-xs ${
        taken
          ? "border-[var(--accent)]/25 bg-[var(--accent-soft)] text-[var(--text)]"
          : "border-[var(--warning)]/25 bg-[var(--warning-soft)] text-[var(--warning)]"
      }`}>
        <div className="flex min-w-0 items-center gap-2">
          <span className={`h-2 w-2 shrink-0 rounded-full ${taken ? "bg-[var(--accent)]" : "bg-[var(--warning)]"}`} />
          <span className="truncate">
            {manual.reason || manual.label
              ? String(manual.reason || manual.label)
              : "You are controlling this browser — click, scroll, select, or type normally."}
          </span>
        </div>
        {typeof manual.id === "string" && manual.id && (
          <button type="button" disabled={busy}
            onClick={() => void command("lease", { action: "defer-handoff", handoffId: manual.id })}
            className="shrink-0 rounded-md px-2 py-0.5 text-[11px] font-medium text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)] disabled:opacity-40">
            Skip
          </button>
        )}
      </div>
    )}
    <LiveError error={error} onDismiss={() => setError(null)} />

    {/* Browser viewport stage */}
    <div ref={stageRef} data-testid="browser-stage"
      className={`relative flex min-h-0 min-w-0 flex-1 items-center justify-center overflow-hidden ${
        preserveAspect ? "bg-[var(--bg-subtle)]" : "bg-[var(--bg)]"
      } ${
        agentHighlight
          ? "ring-2 ring-inset ring-[var(--accent)]/60"
          : taken
            ? "ring-1 ring-inset ring-[var(--accent)]/35"
            : ""
      }`}>
      <PreviewFrame cursor={agentCursor} taken={taken} width={fallbackCursorW} height={fallbackCursorH}
        className={
          !showStage
            ? "hidden"
            : !preserveAspect
              ? "relative h-full w-full overflow-hidden"
              : "relative max-h-full max-w-full overflow-hidden rounded-lg border border-[var(--border-strong)] bg-white shadow-md"
        }
        style={fittedFrameStyle}>
        <canvas ref={canvasRef} role="img" aria-label="Live browser viewport" tabIndex={showStage ? 0 : -1}
          style={{ cursor: cssCursor || "default" }}
          className={`block h-full w-full select-none outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-[var(--accent)] ${
            taken ? "touch-none" : ""
          }`} onPointerDown={handlePointerDown} onPointerUp={handlePointerUp} onPointerMove={handlePointerMove}
          onPointerCancel={handlePointerUp} onLostPointerCapture={handlePointerUp}
          onContextMenu={(event) => {
            if (taken || (!isBrowserStepActive && hasVisualBinding)) {
              event.preventDefault();
            }
          }} onKeyDown={handleKeyDown} onKeyUp={handleKeyUp}
          onPaste={(event) => {
            if (taken) {
              event.preventDefault();
              sendWsInput("type", { text: event.clipboardData.getData("text/plain") });
            }
          }} />
      </PreviewFrame>

      {!showStage && <div className="flex flex-col items-center justify-center gap-3 px-6 text-center">
        <Globe size={26} strokeWidth={1.25} className="text-[var(--text-muted)]" />
        <p className="text-xs text-[var(--text-muted)]">
          {state.connected === true
            ? "Browser connected — waiting for the agent to open a page."
            : "Browser activates automatically when the agent navigates."}
        </p>
        {state.connected !== true && <button type="button" disabled={busy} onClick={() => void command("connect")}
          className="inline-flex items-center gap-1.5 rounded-md bg-[var(--surface)] px-3.5 py-1.5 text-[13px] font-medium text-[var(--text)] ring-1 ring-[var(--border-strong)] transition hover:bg-[var(--surface-hover)] disabled:opacity-40">
          <Play size={12} />
          {busy ? "Starting…" : "Launch browser"}
        </button>}
      </div>}

      {/* Screen-reader status readout */}
      <span role="status" className="sr-only">{taken ? "You have control" : isBrowserStepActive ? "Agent interacting" : connection}</span>
    </div>
  </section>;
}

function DesktopStage({ sessionId, mode }: { sessionId: string; mode: "computer" | "docker" }) {
  const liveVersion = useAppStore((s) => s.liveVersion);
  const agentActiveSurface = useAppStore((s) => s.agentActiveSurface);
  const activityLabel = useAppStore((s) => s.runsById[sessionId]?.activityLabel ?? null);
  const [state, setState] = useState<RecordValue>({});
  const [frameSrc, setFrameSrc] = useState("");
  const [frameSize, setFrameSize] = useState<{ width: number; height: number }>({ width: 0, height: 0 });
  const [frameId, setFrameId] = useState("");
  const [pointerHint, setPointerHint] = useState<RecordValue | null>(null);
  const [streamStatus, setStreamStatus] = useState<"idle" | "live" | "snapshot">("idle");
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  const [refreshTick, setRefreshTick] = useState(0);
  const imageRef = useRef<HTMLImageElement>(null);
  const wsRef = useRef<WebSocket | null>(null);
  const streamStatusRef = useRef<"idle" | "live" | "snapshot">("idle");
  const blobUrlRef = useRef("");
  const aliveRef = useRef(true);
  const snapshotRequestRef = useRef(0);
  const runCommand = useLiveCommand(aliveRef, setError, setBusy);

  const provider =
    typeof state.provider === "string"
      ? state.provider
      : mode === "docker"
        ? "docker_desktop"
        : "local_mac";
  const linuxBackend = isLinuxProvider(provider);
  const providerMatchesMode = mode === "docker" ? linuxBackend : !linuxBackend;
  const taken = state.lockedBy === "user" || state.userControl === true || Boolean(state.interruptionReason);
  const agentAccess = (linuxBackend ? state.inputAuthorized ?? state.agentAccess : state.agentAccess) !== false;
  const connected = state.connected === true;
  const available = state.available !== false;
  const permsObj = record(state.permissions);
  const missingMacPerms = !linuxBackend
    ? (["input_monitoring", "accessibility", "screen_recording"] as const).filter((k) => permsObj[k] === false)
    : [];
  const agentControlling =
    providerMatchesMode &&
    connected &&
    !taken &&
    agentAccess &&
    (state.lockedBy === "agent" || state.agentBound === true || agentActiveSurface === mode);
  const appTitle = typeof state.app === "string" && state.app ? state.app : null;
  const desktopCursor = useMemo<AgentCursorState | null>(() => {
    if (taken) return null;
    const raw = record(pointerHint ?? state.agentPointer);
    const vw = frameSize.width || Number(raw.width) || 1280;
    const vh = frameSize.height || Number(raw.height) || 800;
    const events = Array.isArray(raw.events) ? raw.events : [];
    const latest = record(events.at(-1));
    const point = record(Array.isArray(latest.points) ? latest.points.at(-1) : null);
    const nx = Number(point.x);
    const ny = Number(point.y);
    const viewport = { active: true, viewport_w: vw, viewport_h: vh, updated_ms: Date.now() };
    if (Number.isFinite(nx) && Number.isFinite(ny)) {
      const kind = typeof latest.kind === "string" ? latest.kind : "move";
      const seq = Number(latest.sequence) || events.length;
      return parseAgentCursor({
        ...viewport,
        x: nx <= 1 && ny <= 1 ? nx * vw : nx,
        y: nx <= 1 && ny <= 1 ? ny * vh : ny,
        phase: kind === "click" ? "clicking" : kind === "scroll" ? "scrolling" : "browsing",
        click_seq: kind === "click" ? seq : 0, cursor_seq: seq, intent: kind,
        label: ({ click: "Clicking", drag: "Dragging", move: "Moving" } as Record<string, string>)[kind] ?? kind,
      });
    }
    if (typeof raw.x === "number" && typeof raw.y === "number") {
      const method = typeof raw.method === "string" ? raw.method : null;
      return parseAgentCursor({
        ...viewport, x: raw.x, y: raw.y, phase: "clicking", click_seq: 1, cursor_seq: 1,
        intent: method ?? "acting", label: method ?? "Agent",
      });
    }
    return null;
  }, [taken, pointerHint, state.agentPointer, frameSize.width, frameSize.height]);

  const replaceFrameBlob = useCallback((nextBlobUrl: string) => {
    revokeBlobUrl(blobUrlRef.current);
    blobUrlRef.current = nextBlobUrl;
    setFrameSrc(nextBlobUrl);
  }, []);

  const fetchPreviewSnapshot = useCallback(
    async (providerHint?: string) => {
      const request = ++snapshotRequestRef.current;
      try {
        const res = await liveRead(`preview:${sessionId}:${providerHint ?? ""}`, () => api.getComputerPreview(sessionId, providerHint));
        if (!aliveRef.current || snapshotRequestRef.current !== request) return;
        if (res.status === "ok") {
          const result = record(res.result);
          const img = record(result.image);
          const data = typeof img.data === "string" ? img.data : "";
          const mime = typeof img.mime_type === "string" ? img.mime_type : "image/jpeg";
          if (data) {
            revokeBlobUrl(blobUrlRef.current);
            blobUrlRef.current = "";
            setFrameSrc(`data:${mime};base64,${data}`);
            setStreamStatus("snapshot");
          }
          if (typeof res.frame_id === "string") setFrameId(res.frame_id);
          const w = Number(result.width) || 0;
          const h = Number(result.height) || 0;
          if (w && h) setFrameSize({ width: w, height: h });
          if (res.agent_pointer && typeof res.agent_pointer === "object") {
            setPointerHint(record(res.agent_pointer));
          }
          setError(null);
        } else if (res.error) {
          const errObj = record(res.error);
          const msg =
            typeof res.error === "string"
              ? res.error
              : typeof errObj.message === "string"
                ? errObj.message
                : null;
          if (msg && !/no selected window|no preview grant|select an open window|not running|workstation is off/i.test(msg)) setError(msg);
        }
      } catch {
        // Optional when no window/container is started yet
      }
    },
    [sessionId],
  );

  useEffect(() => {
    aliveRef.current = true;
    return () => {
      aliveRef.current = false;
      revokeBlobUrl(blobUrlRef.current);
      blobUrlRef.current = "";
    };
  }, []);

  useEffect(() => {
    let cancelled = false;
    void liveRead(`computer:${sessionId}:${liveVersion}:${refreshTick}`, () => api.getComputerState(sessionId))
      .then((nextState) => {
        if (cancelled) return;
        setState(nextState);
        const currentProvider = typeof nextState.provider === "string" ? nextState.provider : "";
        const matches =
          mode === "docker" ? isLinuxProvider(currentProvider) : !isLinuxProvider(currentProvider);
        if (matches && (nextState.connected === true || nextState.previewAvailable === true)) {
          if (mode === "docker" || isLinuxProvider(currentProvider) || (streamStatusRef.current !== "live" && (nextState.app || nextState.agentBound))) {
            void fetchPreviewSnapshot(isLinuxProvider(currentProvider) ? currentProvider : undefined);
          }
        }
      })
      .catch((reason: unknown) => {
        if (!cancelled && !(reason instanceof Error && reason.name === "AbortError")) setError(message(reason));
      });
    return () => {
      cancelled = true;
    };
  }, [sessionId, mode, liveVersion, refreshTick, fetchPreviewSnapshot]);

  useEffect(() => {
    if (mode !== "computer" || linuxBackend || !available) return;
    return reconnectingSocket(
      `/api/sessions/${encodeURIComponent(sessionId)}/computer/ws?codec=jpeg&fps=15`,
      wsRef,
      {
        message: (event) => {
          if (event.data instanceof ArrayBuffer) {
            const decoded = decodeComputerWsJpeg(event.data);
            if (decoded) {
              snapshotRequestRef.current += 1;
              replaceFrameBlob(URL.createObjectURL(decoded.blob));
              if (decoded.width && decoded.height) {
                setFrameSize({ width: decoded.width, height: decoded.height });
              }
              streamStatusRef.current = "live";
              setStreamStatus("live");
            }
            return;
          }
          if (typeof event.data !== "string") return;
          try {
            const msg = record(JSON.parse(event.data));
            if (msg.type === "status" && msg.state) {
              setState(record(msg.state));
            } else if (msg.type === "frame_id" && typeof msg.frame_id === "string") {
              setFrameId(msg.frame_id);
            } else if (msg.type === "fallback") {
              streamStatusRef.current = "idle";
              void fetchPreviewSnapshot();
            }
          } catch {
            // Ignore non-JSON frames
          }
        },
        close: () => {
          streamStatusRef.current = "idle";
        },
        error: () => {
          streamStatusRef.current = "idle";
          void fetchPreviewSnapshot();
        },
      },
    );
  }, [sessionId, mode, linuxBackend, available, refreshTick, replaceFrameBlob, fetchPreviewSnapshot]);

  function selectProvider(targetProvider: "local_mac" | "docker_desktop") {
    return runCommand(async () => {
      const serverProvider = typeof state.provider === "string" ? state.provider : undefined;
      const next =
        targetProvider === "docker_desktop" && linuxBackend
          ? await api.computerOp(sessionId, "refresh", {}, serverProvider)
          : await api.computerOp(sessionId, "provider", { provider: targetProvider });
      if (!aliveRef.current) return;
      setState(next);
      setFrameSrc("");
      setFrameId("");
      setRefreshTick((t) => t + 1);
      const nextProvider = typeof next.provider === "string" ? next.provider : serverProvider;
      if (targetProvider === "docker_desktop") void fetchPreviewSnapshot(nextProvider);
    });
  }

  function toggleLease() {
    return runCommand(async () => {
      const action = taken ? "return" : "take";
      const next = await api.computerOp(sessionId, "lease", { action }, linuxBackend ? provider : undefined);
      if (!aliveRef.current) return;
      setState(next);
      if (action === "return") {
        useAppStore.setState((s) => {
          const existing = s.runsById[sessionId];
          return existing?.computerHandoff
            ? { runsById: { ...s.runsById, [sessionId]: { ...existing, computerHandoff: null } } }
            : {};
        });
      }
      if (linuxBackend) void fetchPreviewSnapshot(provider);
    });
  }

  function toggleAgentAccess() {
    if (!linuxBackend) return;
    return runCommand(async () => {
      const next = await api.computerOp(sessionId, "access", { allow: !agentAccess }, provider);
      if (aliveRef.current) setState(next);
    });
  }

  async function sendManualAction(payload: RecordValue) {
    if (!taken) return;
    let activeFrameId = frameId;
    if (!activeFrameId) {
      await fetchPreviewSnapshot(linuxBackend ? provider : undefined);
      activeFrameId = frameId;
    }
    await runCommand(async () => {
      const body: RecordValue = {
        ...(activeFrameId ? { frame_id: activeFrameId } : {}),
        ...(!linuxBackend ? { request_id: makeManualRequestId() } : {}),
        ...payload,
      };
      await api.computerOp(sessionId, "action", body, linuxBackend ? provider : undefined);
      if (aliveRef.current) {
        void fetchPreviewSnapshot(linuxBackend ? provider : undefined);
      }
    }, false);
  }

  function desktopCoords(event: { clientX: number; clientY: number }) {
    const el = imageRef.current;
    if (!el) return null;
    return framePoint(event, el, frameSize.width || el.naturalWidth, frameSize.height || el.naturalHeight);
  }

  function focusActualScreen() {
    if (linuxBackend) return;
    return runCommand(async () => { await api.computerOp(sessionId, "focus", {}); }, false);
  }

  function handleViewportClick(event: MouseEvent<HTMLImageElement>) {
    if (!taken) {
      if (!linuxBackend) {
        void focusActualScreen();
      }
      return;
    }
    const coords = desktopCoords(event);
    if (!coords) return;
    event.currentTarget.focus();
    const btn = event.button === 1 ? "middle" : "left";
    void sendManualAction({ action: "click", x: coords.x, y: coords.y, button: btn });
  }

  function handleViewportContextMenu(event: MouseEvent<HTMLImageElement>) {
    if (!taken) return;
    event.preventDefault();
    const coords = desktopCoords(event);
    if (!coords) return;
    event.currentTarget.focus();
    void sendManualAction({ action: "click", x: coords.x, y: coords.y, button: "right" });
  }

  function handleViewportWheel(event: WheelEvent<HTMLImageElement>) {
    if (!taken) return;
    const direction =
      Math.abs(event.deltaY) >= Math.abs(event.deltaX)
        ? event.deltaY > 0
          ? "down"
          : "up"
        : event.deltaX > 0
          ? "right"
          : "left";
    void sendManualAction({ action: "scroll", direction, amount: 3 });
  }

  function handleViewportKey(event: KeyboardEvent<HTMLImageElement>) {
    if (!acceptsKey(event, taken, true)) return;
    const input = keyInput(event);
    void sendManualAction({ action: input.text !== undefined ? "type" : "key", ...input });
  }

  const statusLabel = taken
    ? "You have control"
    : !agentAccess
      ? "Agent paused"
      : agentControlling
        ? "Agent controlling"
        : !providerMatchesMode
          ? mode === "docker"
            ? "Linux desktop off"
            : "Local desktop standby"
          : connected
            ? streamStatus === "live"
              ? "Live"
              : "Connected"
            : available
              ? "Ready"
              : "Unavailable";

  return <section className="flex h-full min-h-0 flex-col bg-[var(--bg)]"
    aria-label={`${mode === "docker" ? "Linux desktop" : "Computer"} live view`}>
    {/* Single 36px slim desktop header */}
    <div className="flex h-9 shrink-0 items-center justify-between gap-2 border-b border-[var(--border)] bg-[var(--bg-subtle)] px-3">
      <div className="flex min-w-0 items-center gap-2">
        <span role="status"
          className={`inline-flex items-center gap-1.5 text-[13px] font-medium ${
            taken
              ? "text-[var(--warning)]"
              : !agentAccess
                ? "text-[var(--danger)]"
                : agentControlling
                  ? "text-[var(--accent)]"
                  : "text-[var(--text-secondary)]"
          }`}>
          <span aria-hidden="true"
            className={`h-1.5 w-1.5 rounded-full ${
              taken
                ? "bg-[var(--warning)]"
                : !agentAccess
                  ? "bg-[var(--danger)]"
                  : agentControlling
                    ? "animate-pulse bg-[var(--accent)]"
                    : connected && providerMatchesMode
                      ? "bg-[var(--success)]"
                      : "bg-[var(--text-muted)]"
            }`} />
          {statusLabel}
        </span>
        {appTitle && <span className="truncate text-xs text-[var(--text-muted)]" title={appTitle}>
          · {appTitle}
        </span>}
      </div>

      <div className="flex items-center gap-0.5">
        {linuxBackend && taken && <IconButton disabled={busy} onClick={() => void sendManualAction({ action: "terminal" })} label="Open terminal" title="Open terminal"><Terminal size={13} /></IconButton>}
        {linuxBackend && <IconButton disabled={busy} onClick={() => void toggleAgentAccess()} label={agentAccess ? "Pause agent" : "Allow agent"}
          title={agentAccess ? "Pause agent desktop access" : "Allow agent desktop access"}>
          {agentAccess ? <Pause size={13} /> : <Play size={13} />}
        </IconButton>}
        <IconButton disabled={busy} label="Refresh desktop view" title="Refresh"
          onClick={() => {
            setError(null);
            setRefreshTick((t) => t + 1);
            if (providerMatchesMode) void fetchPreviewSnapshot(linuxBackend ? provider : undefined);
          }}><RefreshCw size={12} /></IconButton>
        {!linuxBackend && frameSrc && <IconButton disabled={busy} label="Open on screen" title="Jump to actual app window on screen" onClick={() => void focusActualScreen()}><ExternalLink size={12} /></IconButton>}

        {mode === "docker" && <Popover.Root>
          <Popover.Trigger asChild><button type="button" aria-label="Computer options" className={iconBtn}><MoreHorizontal size={13} /></button></Popover.Trigger>
          <Popover.Portal>
            <Popover.Content align="end" sideOffset={6} className="z-50 rounded-xl border border-[var(--border)] bg-[var(--surface-elevated)] p-1 shadow-xl">
              <button type="button" disabled={busy} onClick={() => {
                void runCommand(async () => {
                  await api.machineCommand(sessionId, "/machine stop");
                  if (aliveRef.current) setRefreshTick((t) => t + 1);
                });
              }} className="rounded-md px-2 py-1.5 text-[13px] text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]">Stop workstation</button>
            </Popover.Content>
          </Popover.Portal>
        </Popover.Root>}
      </div>
    </div>

    <LiveError error={error} onDismiss={() => setError(null)} />

    {/* Full-bleed live desktop stage */}
    <div
      className={`relative flex min-h-0 flex-1 items-center justify-center overflow-hidden bg-[var(--bg)] ${
        agentControlling ? "ring-1 ring-inset ring-[var(--accent)]/60" : ""
      }`}>
      {providerMatchesMode && frameSrc ? (
        <div className="flex h-full w-full items-center justify-center overflow-auto">
          <PreviewFrame className="relative inline-flex max-h-full max-w-full" cursor={desktopCursor} taken={taken}
            width={frameSize.width || 1280} height={frameSize.height || 800}>
            <img ref={imageRef} src={frameSrc} alt={mode === "docker" ? "Live Linux desktop viewport" : "Live computer viewport"}
              title={taken ? "Click to interact" : !linuxBackend ? "Click to open actual window on screen" : undefined}
              draggable={false} tabIndex={taken ? 0 : -1}
              className={`block max-h-full max-w-full select-none object-contain outline-none focus-visible:ring-2 focus-visible:ring-[var(--accent)] ${
                taken ? "cursor-crosshair" : !linuxBackend ? "cursor-pointer" : ""
              }`} onClick={handleViewportClick} onContextMenu={handleViewportContextMenu}
              onWheel={handleViewportWheel} onKeyDown={handleViewportKey}
              onPaste={(e) => {
                if (!taken) return;
                const text = e.clipboardData.getData("text");
                if (text) {
                  e.preventDefault();
                  void sendManualAction({ action: "type", text });
                }
              }} />
          </PreviewFrame>
        </div>
      ) : (
        <div className="flex flex-col items-center justify-center gap-3 px-6 text-center">
          <Monitor size={26} strokeWidth={1.25} className="text-[var(--text-muted)]" />
          <div className="space-y-1">
            <p className="text-xs font-medium text-[var(--text-secondary)]">{mode === "docker" ? "Computer (Linux)" : "Computer"}</p>
            <p className="max-w-xs text-[13px] leading-relaxed text-[var(--text-muted)]">
              {mode === "docker"
                ? "Activates automatically when the agent uses the Linux desktop."
                : "Activates automatically when the agent controls your desktop."}
            </p>
          </div>
          {missingMacPerms.length > 0 && (
            <div className="flex flex-wrap justify-center gap-1.5">
              {missingMacPerms.map((kind) => (
                <button
                  key={kind}
                  type="button"
                  disabled={busy}
                  onClick={() => void runCommand(async () => {
                    const next = await api.computerOp(sessionId, "permission", { kind, open_settings: true });
                    if (aliveRef.current) setState((prev) => ({ ...prev, permissions: next }));
                  })}
                  className="rounded-md border border-[var(--border-strong)] bg-[var(--surface)] px-2.5 py-1 text-[12px] font-medium text-[var(--text)] transition hover:bg-[var(--surface-hover)] disabled:opacity-40"
                >
                  Allow {kind === "input_monitoring" ? "Input Monitoring" : kind === "accessibility" ? "Accessibility" : "Screen Recording"}
                </button>
              ))}
            </div>
          )}
          {(!providerMatchesMode || mode === "docker") && <button type="button" disabled={busy}
            onClick={() => void selectProvider(mode === "docker" ? "docker_desktop" : "local_mac")}
            className="inline-flex items-center gap-1.5 rounded-md bg-[var(--surface)] px-3.5 py-1.5 text-[13px] font-medium text-[var(--text)] ring-1 ring-[var(--border-strong)] transition hover:bg-[var(--surface-hover)] disabled:opacity-40">
            <Play size={12} />
            {busy
              ? "Starting…"
              : mode === "docker"
                ? "Start Linux Desktop"
                : "Switch to Computer"}
          </button>}
        </div>
      )}

      {agentControlling && <div role="status"
        className="pointer-events-none absolute top-3 left-1/2 z-10 flex -translate-x-1/2 items-center gap-2 rounded-full bg-[var(--text)] px-3 py-1 text-xs font-medium text-[var(--bg)] shadow-lg">
        <span aria-hidden="true" className="h-1.5 w-1.5 animate-pulse rounded-full bg-[var(--accent)]" />
        <span className="max-w-52 truncate">
          {dedupeActivityLabel(activityLabel) ||
            (mode === "docker" ? "Agent controlling Linux desktop…" : "Agent controlling desktop…")}
        </span>
      </div>}

      {providerMatchesMode && <button type="button" disabled={busy || !available} onClick={() => void toggleLease()}
        className={`absolute bottom-3 left-3 z-10 inline-flex items-center gap-1.5 rounded-md bg-[var(--surface-elevated)] px-3 py-1.5 text-[13px] disabled:opacity-40 ${taken ? "text-[var(--accent)]" : "text-[var(--text)]"}`}>
        <Hand size={13} />{taken ? "Hand Back" : "Take Over"}
      </button>}
    </div>
  </section>;
}
