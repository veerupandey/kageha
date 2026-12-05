import { useCallback, useEffect, useRef, useState } from "react";
import type { MouseEvent, WheelEvent, KeyboardEvent as ReactKeyboardEvent } from "react";
import { api } from "../api/client";
import type { ComputerState } from "../api/types";
import { isComputerToolName } from "../lib/activityUi";
import { createClientId } from "../lib/clientId";
import { cn } from "../lib/cn";
import { Icon } from "../lib/icons";
import { useAppStore } from "../store";
import { refreshSessionTruth } from "../lib/sessionTruth";
import { useShallow } from "zustand/react/shallow";
import { StageDriver, StageIdentity, StageWindow } from "./shared/Stage";
import { useStageChrome } from "./shared/useStageChrome";
import { ComputerAgentPointer, previewContentRect } from "./ComputerAgentPointer";

const EMPTY: ComputerState = { sessionId: "", available: false, connected: false };

interface ParsedMediaFrame {
  keyframe: boolean;
  isJpeg: boolean;
  seq: number;
  width: number;
  height: number;
  timestampMs: number;
  codec: string;
  avcc: Uint8Array | null;
  sample: Uint8Array;
}

function parseBinaryMediaFrame(buffer: ArrayBuffer): ParsedMediaFrame | null {
  if (buffer.byteLength < 29) return null;
  const view = new DataView(buffer);
  const version = view.getUint8(0);
  if (version !== 1) return null;
  const flags = view.getUint8(1);
  const keyframe = (flags & 0x01) !== 0;
  const isJpeg = (flags & 0x04) !== 0;
  const hiSeq = view.getUint32(2);
  const loSeq = view.getUint32(6);
  const seq = hiSeq * 0x100000000 + loSeq;
  const width = view.getUint16(10);
  const height = view.getUint16(12);
  const timestampMs = view.getFloat64(14);
  const codecLen = view.getUint8(22);
  const avccLen = view.getUint16(23);
  const sampleLen = view.getUint32(25);
  const totalNeeded = 29 + codecLen + avccLen + sampleLen;
  if (buffer.byteLength < totalNeeded) return null;
  const bytes = new Uint8Array(buffer);
  const codec = new TextDecoder().decode(bytes.subarray(29, 29 + codecLen));
  const avccStart = 29 + codecLen;
  const sampleStart = avccStart + avccLen;
  return {
    keyframe,
    isJpeg,
    seq,
    width,
    height,
    timestampMs,
    codec,
    avcc: avccLen > 0 ? bytes.subarray(avccStart, sampleStart) : null,
    sample: bytes.subarray(sampleStart, sampleStart + sampleLen),
  };
}

function containPoint(
  event: MouseEvent<HTMLImageElement | HTMLCanvasElement>,
  target: HTMLImageElement | HTMLCanvasElement,
  viewport: { width: number; height: number },
) {
  const rect = previewContentRect(target, viewport);
  const x = event.clientX - rect.left;
  const y = event.clientY - rect.top;
  if (x < 0 || y < 0 || x >= rect.width || y >= rect.height) return null;
  return {
    x: x / rect.width * viewport.width,
    y: y / rect.height * viewport.height,
  };
}

interface ComputerPanelProps {
  onCollapse?: () => void;
  onOpenBrowser?: () => void;
  machine?: boolean;
  chooseMacBrowser?: boolean;
}

interface MacBrowserWindow {
  pid: number;
  windowId: number;
  browser: string;
  title: string;
}

export function ComputerPanel({ onCollapse, onOpenBrowser, machine = false, chooseMacBrowser = false }: ComputerPanelProps) {
  const sessionId = useAppStore((s) => s.sessionId);
  const currentSessionRef = useRef(sessionId);
  currentSessionRef.current = sessionId;
  const runStatus = useAppStore((s) => s.runStatus);
  const panelMode = useAppStore((s) => s.computerPanelMode);
  const setPanelMode = useAppStore((s) => s.setComputerPanelMode);
  const setSurfaceControlling = useAppStore((s) => s.setSurfaceControlling);
  const pinWorkspaceSurface = useAppStore((s) => s.pinWorkspaceSurface);
  const { agentFrame, activeComputerTool } = useAppStore(
    useShallow((s) => {
      let frame;
      let tool;
      for (let i = s.messages.length - 1; i >= 0; i--) {
        const m = s.messages[i];
        if (!frame && m.computerFrames?.length) {
          frame = m.computerFrames.findLast((f) => f.app !== "Kageha Browser");
        }
        if (!tool && m.toolCards?.length) {
          tool = m.toolCards.findLast((c) => isComputerToolName(c.name) && c.status === "running");
        }
        if (frame && tool) break;
      }
      return { agentFrame: frame, activeComputerTool: tool };
    }),
  );
  const [state, setState] = useState<ComputerState>(EMPTY);
  const hostedLinux = state.provider === "docker_desktop" || state.provider === "linux_host" || state.provider === "ssh_desktop";
  const pollPreview = hostedLinux || state.provider === "local_x11";
  const [text, setText] = useState("");
  const [appName, setAppName] = useState("");
  const [browserWindows, setBrowserWindows] = useState<MacBrowserWindow[] | null>(null);
  const [browserWindowBusy, setBrowserWindowBusy] = useState(false);
  const [browserWindowError, setBrowserWindowError] = useState("");
  const openedBrowserPicker = useRef(false);
  useEffect(() => {
    openedBrowserPicker.current = false;
    setBrowserWindows(null);
    setBrowserWindowBusy(false);
    setBrowserWindowError("");
  }, [sessionId]);
  const [starting, setStarting] = useState(false);
  const [error, setError] = useState("");
  const [inputError,setInputError] = useState("");
  const [liveFrame, setLiveFrame] = useState<{url:string; id?:string; width:number; height:number; pid?:number; windowId?:number; epoch?:string; agentPointer?:ComputerState["agentPointer"]} | null>(null);
  const [h264Active, setH264Active] = useState(false);
  const [wsFallback, setWsFallback] = useState(false);
  const [streamFps, setStreamFps] = useState(0);
  const [lensEnabled, setLensEnabled] = useState(true);
  const [capturing, setCapturing] = useState(false);
  const [failedPreviews, setFailedPreviews] = useState<string[]>([]);
  const previewRef = useRef<HTMLImageElement | null>(null);
  const canvasRef = useRef<HTMLCanvasElement | null>(null);
  const previewStageRef = useRef<HTMLDivElement | null>(null);
  const lensCanvasRef = useRef<HTMLCanvasElement | null>(null);
  const h264SizeRef = useRef<{width:number; height:number}>({width: 0, height: 0});
  const previewTargetRef = useRef("");
  const dragStartRef = useRef<{x:number;y:number} | null>(null);
  const suppressClickRef = useRef(false);
  const captureBusyRef = useRef(false);
  const sseActiveRef = useRef(false);
  const wsActiveRef = useRef(false);
  const inputBusyRef = useRef(false);
  const controlRevision = useRef(0);

  const waitForDesktopPaint = useCallback(() => new Promise<void>((resolve) => {
    requestAnimationFrame(() => requestAnimationFrame(() => resolve()));
  }), []);

  const refresh = useCallback(async () => {
    if (!sessionId || currentSessionRef.current !== sessionId || captureBusyRef.current) return;
    const requestedSession = sessionId;
    const revision = controlRevision.current;
    captureBusyRef.current = true;
    try {
      const next = await api<ComputerState>(`/api/sessions/${encodeURIComponent(sessionId)}/computer`);
      if (currentSessionRef.current !== requestedSession || revision !== controlRevision.current) return;
      const target = `${requestedSession}:${next.provider || ""}:${next.serviceEpoch || ""}:${next.connected}:${next.app || ""}`;
      if (previewTargetRef.current !== target) { setLiveFrame(null); previewTargetRef.current = target; }
      setState(next);
      setError(next.error || "");
      if (next.connected && next.previewAvailable === true && !sseActiveRef.current && !wsActiveRef.current) {
        const reply = await api<{ status: string; frame_id?:string; service_epoch?:string; agent_pointer?:ComputerState["agentPointer"]; result?: { width?:number; height?:number; pid?:number; window_id?:number; image?: { mime_type: string; data: string } }; error?: { message?: string } }>(`/api/sessions/${encodeURIComponent(requestedSession)}/computer/preview`);
        if (currentSessionRef.current !== requestedSession || revision !== controlRevision.current) return;
        const image = reply.result?.image;
        if (reply.status === "ok" && image && ["image/jpeg", "image/png"].includes(image.mime_type)) {
          setLiveFrame({url:`data:${image.mime_type};base64,${image.data}`,id:reply.frame_id,width:reply.result?.width || 0,height:reply.result?.height || 0,pid:reply.result?.pid,windowId:reply.result?.window_id,epoch:reply.service_epoch,agentPointer:reply.agent_pointer});
        } else {
          setLiveFrame(null);
          setError(reply.error?.message || "Desktop preview unavailable");
        }
      }
    } catch (err) {
      if (currentSessionRef.current === requestedSession && revision === controlRevision.current) setError(err instanceof Error ? err.message : String(err));
    } finally {
      captureBusyRef.current = false;
    }
  }, [sessionId]);

  useEffect(() => {
    sseActiveRef.current = false;
    wsActiveRef.current = false;
    setH264Active(false);
    setWsFallback(false);
    setStreamFps(0);
    setState(EMPTY);
    setLiveFrame(null);
    setError("");
    setFailedPreviews([]);
    setInputError("");
  }, [sessionId]);

  useEffect(() => {
    const VideoDecoderCtor = (window as unknown as {
      VideoDecoder?: {
        new (init: { output: (frame: VideoFrame) => void; error: (err: unknown) => void }): {
          state: string;
          configure: (cfg: Record<string, unknown>) => void;
          decode: (chunk: unknown) => void;
          close: () => void;
        };
      };
    }).VideoDecoder;
    const EncodedVideoChunkCtor = (window as unknown as {
      EncodedVideoChunk?: new (init: { type: "key" | "delta"; timestamp: number; data: Uint8Array }) => unknown;
    }).EncodedVideoChunk;

    if (
      !sessionId ||
      pollPreview ||
      !state.connected ||
      state.previewAvailable !== true ||
      wsFallback ||
      typeof WebSocket === "undefined" ||
      typeof VideoDecoderCtor !== "function" ||
      typeof EncodedVideoChunkCtor !== "function"
    ) {
      wsActiveRef.current = false;
      setH264Active(false);
      return;
    }

    const requestedSession = sessionId;
    const proto = window.location.protocol === "https:" ? "wss:" : "ws:";
    const ws = new WebSocket(`${proto}//${window.location.host}/api/sessions/${encodeURIComponent(sessionId)}/computer/ws?codec=h264&fps=30`);
    ws.binaryType = "arraybuffer";
    let closed = false;
    let decoderConfigured = false;
    let lastAvccKey = "";
    let sawKeyframe = false;
    let frameCountWindow = 0;
    let windowStart = performance.now();

    const triggerFallback = () => {
      if (closed) return;
      closed = true;
      wsActiveRef.current = false;
      setH264Active(false);
      setLiveFrame(null);
      setWsFallback(true);
      try { ws.close(); } catch { /* noop */ }
    };

    const decoder = new VideoDecoderCtor({
      output: (frame) => {
        if (closed || currentSessionRef.current !== requestedSession) {
          frame.close();
          return;
        }
        const canvas = canvasRef.current;
        if (canvas) {
          const w = frame.displayWidth || h264SizeRef.current.width || 1;
          const h = frame.displayHeight || h264SizeRef.current.height || 1;
          if (canvas.width !== w) canvas.width = w;
          if (canvas.height !== h) canvas.height = h;
          const ctx = canvas.getContext("2d");
          if (ctx) ctx.drawImage(frame, 0, 0, w, h);
        }
        frame.close();
        wsActiveRef.current = true;
        setH264Active(true);
        frameCountWindow += 1;
        const now = performance.now();
        if (now - windowStart >= 1000) {
          setStreamFps(Math.round((frameCountWindow * 1000) / Math.max(1, now - windowStart)));
          frameCountWindow = 0;
          windowStart = now;
        }
      },
      error: () => triggerFallback(),
    });

    ws.onmessage = (event) => {
      if (closed || currentSessionRef.current !== requestedSession) return;
      if (typeof event.data === "string") {
        try {
          const msg = JSON.parse(event.data) as { type?: string; frame_id?: string; state?: ComputerState; pid?: number; window_id?: number };
          if (msg.type === "fallback") {
            triggerFallback();
            return;
          }
          if (msg.type === "status" && msg.state) {
            setState(msg.state);
          } else if (msg.type === "frame_id" && msg.frame_id) {
            setLiveFrame((prev) => ({
              url: prev?.url || "",
              id: msg.frame_id,
              pid: msg.pid,
              windowId: msg.window_id,
              width: h264SizeRef.current.width || prev?.width || 0,
              height: h264SizeRef.current.height || prev?.height || 0,
            }));
          }
        } catch {
          // Ignore malformed control packets.
        }
        return;
      }
      if (event.data instanceof ArrayBuffer) {
        const parsed = parseBinaryMediaFrame(event.data);
        if (!parsed || parsed.isJpeg) return;
        h264SizeRef.current = { width: parsed.width, height: parsed.height };
        if (parsed.keyframe && parsed.avcc) {
          const avccKey = `${parsed.codec}:${parsed.width}x${parsed.height}:${parsed.avcc.length}`;
          if (!decoderConfigured || avccKey !== lastAvccKey) {
            try {
              decoder.configure({
                codec: parsed.codec || "avc1.42E01F",
                description: parsed.avcc,
                codedWidth: parsed.width,
                codedHeight: parsed.height,
                optimizeForLatency: true,
                hardwareAcceleration: "prefer-hardware",
              });
              decoderConfigured = true;
              lastAvccKey = avccKey;
            } catch {
              triggerFallback();
              return;
            }
          }
        }
        if (!decoderConfigured) return;
        if (!sawKeyframe && !parsed.keyframe) return;
        sawKeyframe = true;
        try {
          decoder.decode(new EncodedVideoChunkCtor({
            type: parsed.keyframe ? "key" : "delta",
            timestamp: Math.round(parsed.timestampMs * 1000),
            data: parsed.sample,
          }));
        } catch {
          triggerFallback();
        }
      }
    };
    ws.onerror = () => triggerFallback();
    ws.onclose = triggerFallback;

    return () => {
      closed = true;
      wsActiveRef.current = false;
      setH264Active(false);
      try { if (decoder.state !== "closed") decoder.close(); } catch { /* noop */ }
      try { ws.close(); } catch { /* noop */ }
    };
  }, [sessionId, pollPreview, state.connected, state.previewAvailable, wsFallback]);

  useEffect(() => {
    const hasWebCodecs =
      typeof WebSocket !== "undefined" &&
      typeof (window as unknown as { VideoDecoder?: unknown }).VideoDecoder === "function" &&
      typeof (window as unknown as { EncodedVideoChunk?: unknown }).EncodedVideoChunk === "function";
    if (
      !sessionId ||
      pollPreview ||
      !state.connected ||
      state.previewAvailable !== true ||
      typeof EventSource === "undefined" ||
      (hasWebCodecs && !wsFallback)
    ) {
      sseActiveRef.current = false;
      return;
    }
    const requestedSession = sessionId;
    const stream = new EventSource(`/api/sessions/${encodeURIComponent(sessionId)}/computer/stream`);
    const onFrame = (event: MessageEvent) => {
      if (currentSessionRef.current !== requestedSession) return;
      try {
        const payload = JSON.parse(event.data) as {
          status?: string;
          frame_id?: string;
          state?: ComputerState;
          result?: { width?: number; height?: number; pid?: number; window_id?: number; image?: { mime_type: string; data: string } };
        };
        const image = payload.result?.image;
        if (payload.status === "ok" && image && ["image/jpeg", "image/png"].includes(image.mime_type)) {
          sseActiveRef.current = true;
          setLiveFrame({
            url: `data:${image.mime_type};base64,${image.data}`,
            id: payload.frame_id,
            pid: payload.result?.pid,
            windowId: payload.result?.window_id,
            width: payload.result?.width || 0,
            height: payload.result?.height || 0,
          });
          if (payload.state) setState(payload.state);
        }
      } catch {
        // Ignore malformed SSE chunks; polling remains as fallback.
      }
    };
    const onStatus = (event: MessageEvent) => {
      if (currentSessionRef.current !== requestedSession) return;
      try {
        const state = JSON.parse(event.data) as ComputerState;
        if (state.sessionId === requestedSession) setState(state);
      } catch { /* The next status or poll can recover. */ }
    };
    const onFallback = () => {
      sseActiveRef.current = false;
      stream.close();
      void refresh();
    };
    stream.addEventListener("frame", onFrame as EventListener);
    stream.addEventListener("status", onStatus as EventListener);
    stream.addEventListener("fallback", onFallback);
    stream.onerror = onFallback;
    return () => {
      sseActiveRef.current = false;
      stream.removeEventListener("frame", onFrame as EventListener);
      stream.removeEventListener("status", onStatus as EventListener);
      stream.removeEventListener("fallback", onFallback);
      stream.close();
    };
  }, [sessionId, pollPreview, state.connected, state.previewAvailable, wsFallback, refresh]);

  useEffect(() => {
    if (!sessionId) return;
    void refresh();
    const timer = window.setInterval(() => void refresh(), machine ? 700 : runStatus === "running" ? 1500 : 3000);
    return () => window.clearInterval(timer);
  }, [sessionId, runStatus, refresh, machine]);

  useEffect(() => {
    if (panelMode !== "fullscreen") return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.key === "Escape") setPanelMode("expanded");
    };
    window.addEventListener("keydown", onKeyDown);
    document.body.style.overflow = "hidden";
    return () => {
      window.removeEventListener("keydown", onKeyDown);
      document.body.style.overflow = "";
    };
  }, [panelMode, setPanelMode]);

  const call = useCallback(async (path: string, body: Record<string, unknown>, showError = setError) => {
    const changesControl = ["start", "lease", "access", "refresh", "provider"].includes(path);
    const manualInput = path === "action";
    if (manualInput && hostedLinux && !liveFrame?.id) return false;
    if (!sessionId || (!changesControl && !manualInput && captureBusyRef.current)) return;
    if (manualInput && inputBusyRef.current) return;
    if (manualInput) {inputBusyRef.current = true;setInputError("");}
    const requestedSession = sessionId;
    if (changesControl || manualInput) controlRevision.current += 1;
    if (hostedLinux && (changesControl || manualInput)) {
      setLiveFrame(frame => frame ? {...frame, id: undefined} : null);
    }
    else if (!changesControl) captureBusyRef.current = true;
    const revision = controlRevision.current;
    setCapturing(true);
    try {
      await waitForDesktopPaint();
      const next = await api<ComputerState>(`/api/sessions/${encodeURIComponent(sessionId)}/computer/${path}`, {
        method: "POST", headers: { "X-Kageha-Computer": state.provider || "local_mac" }, body: JSON.stringify(manualInput && state.runtime === "rust" ? {...body,frame_id:liveFrame?.id,request_id:createClientId()} : body),
      });
      if (currentSessionRef.current !== requestedSession) return;
      if (revision !== controlRevision.current) return;
      if (manualInput && state.runtime === "rust") {
        const result=next as unknown as {status:string;summary?:string;outcome?:{summary?:string;error?:{message?:string}}};
        if(result.status!=="ok") throw new Error(result.outcome?.error?.message || result.summary || result.outcome?.summary || "Input outcome is uncertain. Inspect the app before trying again.");
        setError("");
      } else {setState(next);setError(next.error || "");}
      if (path === "provider") refreshSessionTruth(requestedSession);
      return true;
    } catch (err) {
      if (currentSessionRef.current !== requestedSession || revision !== controlRevision.current) return false;
      if (manualInput || path === "provider") setInputError(err instanceof Error ? err.message : String(err));
      else showError(err instanceof Error ? err.message : String(err));
      return false;
    } finally {
      if (manualInput) inputBusyRef.current = false;
      if (!changesControl) captureBusyRef.current = false;
      setCapturing(false);
      if (manualInput || changesControl) void refresh();
    }
  }, [sessionId, waitForDesktopPaint, state.runtime, state.provider, hostedLinux, liveFrame, refresh]);

  const requestScreenPermission = async (kind = "screen_recording", openSettings = true) => {
    if (!sessionId) return;
    setStarting(true);
    try {
      await api(`/api/sessions/${encodeURIComponent(sessionId)}/computer/permission`, {
        method: "POST",
        body: JSON.stringify({ kind, open_settings: openSettings }),
      });
      await refresh();
    } catch (err) { setError(err instanceof Error ? err.message : String(err)); }
    finally { setStarting(false); }
  };

  const startSession = async () => {
    setStarting(true);
    try {
      await call("start", { app: appName.trim() });
    } finally {
      setStarting(false);
    }
  };

  const listBrowserWindows = useCallback(async () => {
    if (!sessionId || browserWindowBusy) return;
    const requestedSession = sessionId;
    setBrowserWindowBusy(true);
    setBrowserWindowError("");
    try {
      const fetchWindows = () => api<{ windows: MacBrowserWindow[] }>(
        `/api/sessions/${encodeURIComponent(requestedSession)}/computer/browser-windows`,
        { headers: { "X-Kageha-Computer": "local_mac" } },
      );
      let reply = await fetchWindows();
      if (!reply.windows.length) {
        // The desktop helper can return an empty list while it starts.
        await new Promise(resolve => window.setTimeout(resolve, 400));
        if (currentSessionRef.current !== requestedSession) return;
        reply = await fetchWindows();
      }
      if (currentSessionRef.current === requestedSession) {
        const titles = new Set(reply.windows.map(window => `${window.pid}:${window.title}`));
        setBrowserWindows(reply.windows.filter(window => !window.title.startsWith("Find in page\n")
          || !titles.has(`${window.pid}:${window.title.slice("Find in page\n".length).trim()}`)));
      }
    } catch (error) {
      if (currentSessionRef.current === requestedSession) {
        setBrowserWindowError(error instanceof Error ? error.message : "Could not list open Mac browser windows.");
      }
    } finally {
      if (currentSessionRef.current === requestedSession) setBrowserWindowBusy(false);
    }
  }, [sessionId, browserWindowBusy]);

  useEffect(() => {
    if (!chooseMacBrowser || state.provider !== "local_mac" || !state.available
      || openedBrowserPicker.current) return;
    openedBrowserPicker.current = true;
    void listBrowserWindows();
  }, [chooseMacBrowser, state.provider, state.available, listBrowserWindows]);

  const selectBrowserWindow = async (window: MacBrowserWindow) => {
    if (!sessionId || browserWindowBusy) return;
    const requestedSession = sessionId;
    setBrowserWindowBusy(true);
    setBrowserWindowError("");
    setLiveFrame(null);
    try {
      if (await call("start", { pid: window.pid, window_id: window.windowId }, setBrowserWindowError)
        && currentSessionRef.current === requestedSession) {
        setBrowserWindows(null);
        refreshSessionTruth(requestedSession);
        void refresh();
      }
    } finally {
      if (currentSessionRef.current === requestedSession) setBrowserWindowBusy(false);
    }
  };

  const setDriver = (who: "agent" | "you") => {
    const userHas = state.lockedBy === "user";
    if (who === "you") pinWorkspaceSurface("live");
    if (who === "you" && (!userHas || !!state.interruptionReason)) void call("lease", { action: "take" });
    if (who === "agent" && userHas) void call("lease", { action: "return" });
  };
  const stageElement = (): HTMLImageElement | HTMLCanvasElement | null => h264Active ? canvasRef.current : previewRef.current;
  const stageViewport = (el: HTMLImageElement | HTMLCanvasElement) => ({
    width: Number(
      liveFrame?.width ||
        h264SizeRef.current.width ||
        state.frame?.width ||
        (el instanceof HTMLImageElement ? el.naturalWidth : el.width) ||
        1,
    ),
    height: Number(
      liveFrame?.height ||
        h264SizeRef.current.height ||
        state.frame?.height ||
        (el instanceof HTMLImageElement ? el.naturalHeight : el.height) ||
        1,
    ),
  });
  const pointForEvent = (event: MouseEvent<HTMLImageElement | HTMLCanvasElement>) => {
    const el = stageElement();
    return el ? containPoint(event, el, stageViewport(el)) : null;
  };
  const onPreviewClick = (event: MouseEvent<HTMLImageElement | HTMLCanvasElement>, count = 1) => {
    if (suppressClickRef.current) {suppressClickRef.current=false;return;}
    if (state.lockedBy !== "user" || state.canControl === false) return;
    const el = stageElement();
    if (!el) return;
    const point = containPoint(event, el, stageViewport(el));
    if (!point) return;
    void call("action", {
      action: "click",
      x: point.x,
      y: point.y,
      ...(count > 1 ? { count } : {}),
      ...(event.type === "contextmenu" ? { button: "right" } : {}),
    });
  };
  const onPreviewKey = (event: ReactKeyboardEvent<HTMLImageElement | HTMLCanvasElement>) => {
    if (state.lockedBy !== "user" || state.canControl === false) return;
    const names:Record<string,string>={Enter:"return",Escape:"escape",Backspace:"backspace",Delete:"delete",ArrowLeft:"left",ArrowRight:"right",ArrowUp:"up",ArrowDown:"down",Tab:"tab"," ":"space",PageUp:"pageup",PageDown:"pagedown",Home:"home",End:"end"};
    const mapped = names[event.key];
    if (mapped || ((event.metaKey || event.ctrlKey || event.altKey) && event.key.length === 1)) {
      event.preventDefault();
      const k = mapped || event.key.toLowerCase();
      void call("action",{action:"key",key:[event.metaKey&&"cmd",event.ctrlKey&&"ctrl",event.altKey&&"alt",event.shiftKey&&"shift",k].filter(Boolean).join("+")});
      return;
    }
    if (!event.metaKey && !event.ctrlKey && !event.altKey && event.key.length === 1) {
      event.preventDefault();
      void call("action", { action: "type", text: event.key });
    }
  };
  const onPreviewWheel = (event: WheelEvent<HTMLImageElement | HTMLCanvasElement>) => {
    if (state.lockedBy !== "user" || state.canControl === false) return;
    event.preventDefault();
    void call("action", {
      action: "scroll",
      direction: Math.abs(event.deltaX) > Math.abs(event.deltaY)
        ? (event.deltaX > 0 ? "right" : "left")
        : (event.deltaY > 0 ? "down" : "up"),
      amount: 3,
    });
  };

  const waitingOnAgent = Boolean(state.agentBound || activeComputerTool);
  const controlling = state.lockedBy === "user";
  const { visible: chromeVisible, bind: chromeBind, noteAction } = useStageChrome(controlling);
  useEffect(() => {
    setSurfaceControlling(state.lockedBy === "user");
  }, [state.lockedBy, setSurfaceControlling]);
  const chromeArmed = useRef(false);
  useEffect(() => {
    if (!state.frameVersion && !state.lastAction) return;
    if (!chromeArmed.current) {
      chromeArmed.current = true;
      return;
    }
    noteAction();
  }, [state.frameVersion, state.lastAction, noteAction]);
  const maximized = panelMode === "fullscreen";
  const path = state.frame?.path || state.frame?.thumb_path || "";
  const fileFrameUrl = path && sessionId
    ? `/api/sessions/${encodeURIComponent(sessionId)}/files/${path.split("/").map(encodeURIComponent).join("/")}?v=${state.frameVersion || 0}`
    : "";
  const appLabel = state.app || agentFrame?.app || "Desktop";
  const browserApp = /comet|chrome|safari|firefox|arc|brave|edge/i.test(appLabel);
  const toolAction = activeComputerTool?.name
    .replace(/^.*computer_/, "")
    .replaceAll("_", " ");
  const actionLabel = toolAction || agentFrame?.action || state.lastAction || state.frame?.action || "";
  const frameW = Number(state.frame?.width || 0);
  const frameH = Number(state.frame?.height || 0);
  const stubFrame = frameW > 0 && frameH > 0 && (frameH < 80 || frameW < 160 || frameW / frameH >= 12);
  // Native desktop work may target a browser window too.
  const hasCapturedFrame = Boolean(agentFrame?.url || fileFrameUrl);
  // The polled frame is the current desktop; transcript thumbnails may be stale.
  // A failed image must fall through to another source or the reconnect UI.
  const previewUrl = (state.previewAvailable === true ? [liveFrame?.url] : [!stubFrame && fileFrameUrl, agentFrame?.url])
    .find((url): url is string => Boolean(url) && !failedPreviews.includes(String(url))) || "";
  const hasPreview = h264Active || Boolean(previewUrl);
  const agentPointer = !controlling && !state.interruptionReason && state.sessionId === sessionId
    ? (hostedLinux ? liveFrame?.agentPointer : state.agentPointer) : null;
  const pointerFrameMatches = Boolean(agentPointer && liveFrame
    && (hostedLinux
      ? agentPointer.desktopEpoch && agentPointer.desktopEpoch === liveFrame.epoch && liveFrame.epoch === state.serviceEpoch
      : agentPointer.pid !== undefined && agentPointer.pid === liveFrame.pid && agentPointer.windowId === liveFrame.windowId));
  useEffect(() => {
    if (!lensEnabled || !hasPreview || !state.lastActionBounds || !lensCanvasRef.current) return;
    const source = h264Active ? canvasRef.current : previewRef.current;
    if (!source) return;
    const srcW = source instanceof HTMLImageElement ? source.naturalWidth : source.width;
    const srcH = source instanceof HTMLImageElement ? source.naturalHeight : source.height;
    if (!srcW || !srcH) return;
    const b = state.lastActionBounds;
    const wb = b.window_bounds;
    const baseW = wb?.width && wb.width > 0 ? wb.width : (liveFrame?.width || h264SizeRef.current.width || srcW);
    const baseH = wb?.height && wb.height > 0 ? wb.height : (liveFrame?.height || h264SizeRef.current.height || srcH);
    const cx = ((b.x - (wb?.x ?? 0) + b.width / 2) / Math.max(1, baseW)) * srcW;
    const cy = ((b.y - (wb?.y ?? 0) + b.height / 2) / Math.max(1, baseH)) * srcH;
    const cropSize = 56;
    const sx = Math.max(0, Math.min(srcW - cropSize, cx - cropSize / 2));
    const sy = Math.max(0, Math.min(srcH - cropSize, cy - cropSize / 2));
    const lensCanvas = lensCanvasRef.current;
    const ctx = lensCanvas.getContext("2d");
    if (!ctx) return;
    ctx.clearRect(0, 0, lensCanvas.width, lensCanvas.height);
    try {
      ctx.drawImage(source, sx, sy, cropSize, cropSize, 0, 0, lensCanvas.width, lensCanvas.height);
    } catch {
      // Cross-origin or unloaded image in tests; CSS overlay remains active.
    }
  }, [lensEnabled, hasPreview, h264Active, state.lastActionBounds, liveFrame]);
  const missingPermissions = !hostedLinux && state.provider !== "local_x11" && state.permissions
    ? [
        state.permissions.accessibility === false ? { kind: "accessibility", label: "Accessibility" } : null,
        state.permissions.screen_recording === false ? { kind: "screen_recording", label: "Screen Recording" } : null,
        state.permissions.input_monitoring === false ? { kind: "input_monitoring", label: "Input Monitoring" } : null,
      ].filter((p): p is { kind: string; label: string } => p !== null)
    : [];
  useEffect(() => {
    if (!machine) return;
    useAppStore.setState({ machineScreenConnected: hasPreview && !error });
    return () => useAppStore.setState({ machineScreenConnected: false });
  }, [machine, hasPreview, error]);

  const previewUnsupported = state.previewAvailable === false;
  const previewError = error && !/^waiting for /i.test(error);
  const statusLine = controlling
    ? "You control it"
    : actionLabel
      ? `${appLabel} · ${actionLabel}`
      : waitingOnAgent
        ? `Agent on ${appLabel}`
        : state.connected
          ? "Watching"
          : "Desktop disconnected";

  if (!sessionId) return null;
  const localProvider = state.localProvider || (state.provider === "local_x11" ? "local_x11" : "local_mac");
  const showMacBrowserPicker = !machine && state.provider === "local_mac" && state.available;

  return (
    <section
      className={cn(
        "relative flex min-h-0 flex-col overflow-hidden bg-canvas",
        maximized && "fixed inset-0 z-50 h-screen w-screen border-0 bg-canvas",
        !maximized && "min-h-0 flex-1",
      )}
      aria-label="Live desktop control"
      aria-modal={maximized || undefined}
      {...chromeBind}
    >
      <div className={cn("stage-hud-wrap", showMacBrowserPicker && "computer-stage-hud-wrap", !chromeVisible && "is-hidden")}>
        <div className="stage-hud">
          <StageDriver
            controlling={controlling}
            onAgent={() => setDriver("agent")}
            onYou={() => setDriver("you")}
            label="Who controls this desktop"
          />
          <StageIdentity live={!controlling && waitingOnAgent}>
            <span className="shrink-0 rounded-full bg-surface-hover px-1.5 py-[0.12rem] text-[0.58rem] font-semibold uppercase tracking-[0.14em] text-muted">
              {state.provider === "ssh_desktop" || state.provider === "ssh" ? "SSH" : state.provider === "linux_host" ? "Linux host" : machine ? "Linux" : <select aria-label="Computer desktop" className="bg-transparent text-inherit" disabled={capturing && !captureBusyRef.current}
                value={state.provider === "docker_desktop" ? "docker_desktop" : localProvider}
                onChange={(event) => { setInputError(""); setLiveFrame(null); void call("provider", {provider:event.target.value}); }}>
                <option value={localProvider}>{localProvider === "local_x11" ? "X11 desktop" : "Mac"}</option>
                <option value="docker_desktop">Docker Linux</option>
              </select>}
            </span>
            <span className="stage-host">{statusLine}</span>
          </StageIdentity>
          <div className="stage-actions">
            {hasPreview && state.lastActionBounds ? (
              <button
                type="button"
                className="stage-chip"
                onClick={() => setLensEnabled((v) => !v)}
                aria-pressed={lensEnabled}
                title="Toggle precision target loupe"
              >
                {lensEnabled ? "Lens On" : "Lens Off"}
              </button>
            ) : null}
            {state.inputAuthorized !== undefined && <button className="stage-chip" onClick={() => void call("access", {allow:!state.inputAuthorized})}>{state.inputAuthorized ? "Revoke access" : "Enable agent control"}</button>}
            {onOpenBrowser ? (
              <button type="button" className="stage-icon-btn" onClick={onOpenBrowser} aria-label="Browser" title="Browser">
                <Icon.Globe size={14} />
              </button>
            ) : null}
            {controlling ? (
              <button
                type="button"
                className="stage-icon-btn"
                onClick={() => setPanelMode(maximized ? "expanded" : "fullscreen")}
                aria-label={maximized ? "Exit full screen" : "Maximize"}
                title={maximized ? "Exit full screen (Esc)" : "Maximize"}
              >
                {maximized ? <Icon.Minimize size={14} /> : <Icon.Maximize size={14} />}
              </button>
            ) : null}
            {controlling && onCollapse && !maximized ? (
              <button type="button" className="stage-icon-btn" onClick={onCollapse} aria-label="Collapse panel" title="Collapse panel">
                <Icon.ChevronRight size={15} />
              </button>
            ) : null}
          </div>
        </div>
      </div>
      {showMacBrowserPicker && <div className="flex shrink-0 flex-wrap items-center gap-2 border-b border-line px-3 py-1.5 text-xs">
        {browserApp && state.app && <span className="min-w-0 flex-1 truncate text-muted" title={state.app}>{state.app}</span>}
        <button type="button" className="stage-chip" onClick={() => void listBrowserWindows()} disabled={browserWindowBusy}>
          {browserWindowBusy ? "Updating windows…" : "Switch Mac browser window"}
        </button>
        {browserWindows?.length ? <select aria-label="Open Mac browser windows"
          className="min-w-0 flex-1 rounded border border-line bg-surface px-2 py-1 text-ink"
          value="" disabled={browserWindowBusy} onChange={event => {
            const selected = browserWindows.find(window => `${window.pid}:${window.windowId}` === event.target.value);
            if (selected) void selectBrowserWindow(selected);
          }}>
          <option value="">Choose a window for the agent</option>
          {browserWindows.map(window => <option key={`${window.pid}:${window.windowId}`} value={`${window.pid}:${window.windowId}`}>
            {window.browser} · {window.title}
          </option>)}
        </select> : browserWindows && <span role="status">Open a browser window on your Mac.</span>}
        {browserWindowError && <span role="alert">{browserWindowError}</span>}
      </div>}
      <StageWindow>
        <div ref={previewStageRef} className="relative h-full min-h-0 flex-1 overflow-hidden bg-canvas">
            <canvas
              ref={canvasRef}
              data-testid="live-desktop-canvas"
              hidden={!h264Active}
              data-input-ready={hostedLinux && controlling && !!liveFrame?.id}
              aria-label="Live desktop"
              className={cn(
                "absolute left-1/2 top-1/2 h-auto w-auto max-h-full max-w-full -translate-x-1/2 -translate-y-1/2 rounded-[1.25rem] object-contain shadow-[0_24px_80px_rgba(0,0,0,0.55)]",
                controlling ? "cursor-crosshair" : "cursor-default",
              )}
              tabIndex={controlling && state.canControl !== false ? 0 : -1}
              onKeyDown={onPreviewKey}
              onContextMenu={(event) => { event.preventDefault(); onPreviewClick(event); }}
              onMouseDown={(event) => { if (event.button === 0 && controlling && state.canControl !== false) dragStartRef.current = pointForEvent(event); }}
              onMouseUp={(event) => { const from = dragStartRef.current; dragStartRef.current = null; const to = pointForEvent(event); if (from && to && Math.hypot(to.x - from.x, to.y - from.y) > 5) { suppressClickRef.current = true; void call("action", { action: "drag", from_x: from.x, from_y: from.y, to_x: to.x, to_y: to.y }); } }}
              onMouseLeave={() => { dragStartRef.current = null; }}
              onClick={(event) => onPreviewClick(event, 1)}
              onDoubleClick={(event) => onPreviewClick(event, 2)}
              onWheel={onPreviewWheel}
            />
          {!h264Active && (hasPreview ? (
            <img
              ref={previewRef}
              data-input-ready={hostedLinux && controlling && !!liveFrame?.id}
              src={previewUrl}
              alt="Live desktop"
              onError={() => setFailedPreviews((urls) => [...urls.slice(-7), previewUrl])}
              className={cn(
                "absolute left-1/2 top-1/2 h-auto w-auto max-h-full max-w-full -translate-x-1/2 -translate-y-1/2 rounded-[1.25rem] object-contain shadow-[0_24px_80px_rgba(0,0,0,0.55)]",
                controlling ? "cursor-crosshair" : "cursor-default",
              )}
              draggable={false}
              tabIndex={controlling && state.canControl !== false ? 0 : -1}
              onKeyDown={onPreviewKey}
              onContextMenu={(event)=>{event.preventDefault();onPreviewClick(event);}}
              onMouseDown={(event)=>{if(event.button===0 && controlling && state.canControl !== false)dragStartRef.current=pointForEvent(event);}}
              onMouseUp={(event)=>{const from=dragStartRef.current;dragStartRef.current=null;const to=pointForEvent(event);if(from && to && Math.hypot(to.x-from.x,to.y-from.y)>5){suppressClickRef.current=true;void call("action",{action:"drag",from_x:from.x,from_y:from.y,to_x:to.x,to_y:to.y});}}}
              onMouseLeave={()=>{dragStartRef.current=null;}}
              onClick={(event) => onPreviewClick(event, 1)}
              onDoubleClick={(event) => onPreviewClick(event, 2)}
              onWheel={onPreviewWheel}
            />
          ) : (
            <div className="stage-boot">
              {!previewError && !previewUnsupported && waitingOnAgent && <div className="stage-boot-ring" />}
              <div className="stage-boot-title">
                {previewError ? "Desktop preview unavailable" : previewUnsupported ? "Live desktop preview is not available" : browserApp && !hasCapturedFrame ? "This is a browser window" : waitingOnAgent ? `Waiting for ${appLabel} preview` : state.connected ? "Waiting for a live frame" : "Connect a desktop app"}
              </div>
              <p className="stage-boot-sub">
                {previewError
                  ? error
                  : previewUnsupported
                  ? "Watch the app on your Mac. Agent actions are listed in Activity."
                  : browserApp && !hasCapturedFrame
                  ? "Use Browser for web tasks, or focus a native Mac app."
                  : waitingOnAgent
                    ? "The app is selected. Waiting for the agent to publish a window image."
                    : machine ? "Waiting for the Docker desktop to start." : "Send /computer with a task, or connect an app."}
              </p>
              {(previewError || !state.connected) && hostedLinux && <button className="stage-chip mt-4" onClick={() => void call("refresh", {})}>{state.connected ? "Reconnect Linux desktop" : "Start Linux desktop"}</button>}
              {previewError && /Screen Recording/i.test(error) && <button className="stage-chip mt-4" disabled={starting} onClick={() => void requestScreenPermission("screen_recording", true)}>Enable Screen Recording</button>}
              {missingPermissions.length > 0 && (
                <div data-testid="permission-onboarding" className="mt-4 flex flex-wrap justify-center gap-2 rounded-xl border border-amber-400/25 bg-surface/90 p-3 text-xs">
                  <span className="w-full text-center font-medium text-amber-200">macOS permissions needed</span>
                  {missingPermissions.map((p) => (
                    <button
                      key={p.kind}
                      type="button"
                      className="stage-chip"
                      disabled={starting}
                      onClick={() => void requestScreenPermission(p.kind, true)}
                    >
                      Enable {p.label}
                    </button>
                  ))}
                </div>
              )}
              {!state.connected && !previewUnsupported && !hostedLinux && state.available ? (
                <div className="mt-5 flex w-full max-w-xs gap-2">
                  <input
                    className="min-w-0 flex-1 rounded-full border border-line bg-surface-hover px-3 py-1.5 text-xs text-ink outline-none placeholder:text-muted focus:border-emerald-300/40"
                    value={appName}
                    onChange={(event) => setAppName(event.target.value)}
                    onKeyDown={(event) => { if (event.key === "Enter") void startSession(); }}
                    placeholder="App name · optional"
                    aria-label="Desktop app to connect"
                    disabled={starting || !state.available}
                  />
                  <button
                    type="button"
                    className="rounded-full bg-emerald-400 px-3 py-1.5 text-xs font-semibold text-slate-950 hover:bg-emerald-300 disabled:opacity-60"
                    onClick={() => void startSession()}
                    disabled={starting || !state.available}
                  >
                    {starting ? "…" : "Connect"}
                  </button>
                </div>
              ) : null}
            </div>
          ))}
          <div className="stage-glow" data-who={controlling ? "you" : "agent"} />
          {agentPointer && (!liveFrame || pointerFrameMatches) && (
            <ComputerAgentPointer
              key={`${sessionId}:${state.serviceEpoch}:${agentPointer.scope}`}
              stage={previewStageRef}
              preview={h264Active ? canvasRef : previewRef}
              events={agentPointer.events}
              visible={hasPreview && pointerFrameMatches}
            />
          )}
          {hasPreview && (h264Active || sseActiveRef.current) && (
            <div data-testid="stream-telemetry-badge" className="pointer-events-none absolute left-3 top-[4.2rem] z-[3] rounded-full border border-line bg-surface/90 px-2.5 py-0.5 text-[0.6rem] font-medium text-emerald-300 backdrop-blur-sm">
              {h264Active ? `H.264${streamFps > 0 ? ` · ${streamFps} fps` : ""}` : "SSE · JPEG"}
            </div>
          )}
          {hasPreview && state.lastActionBounds && (() => {
            const b = state.lastActionBounds;
            const wb = b.window_bounds;
            const baseW = wb?.width && wb.width > 0 ? wb.width : liveFrame?.width || h264SizeRef.current.width || 0;
            const baseH = wb?.height && wb.height > 0 ? wb.height : liveFrame?.height || h264SizeRef.current.height || 0;
            const originX = wb?.x ?? 0;
            const originY = wb?.y ?? 0;
            if (baseW <= 0 || baseH <= 0) return null;
            const left = Math.max(0, Math.min(98, ((b.x - originX) / baseW) * 100));
            const top = Math.max(0, Math.min(98, ((b.y - originY) / baseH) * 100));
            const w = b.width > 0 ? Math.max(2, Math.min(100 - left, (b.width / baseW) * 100)) : 2.5;
            const h = b.height > 0 ? Math.max(2, Math.min(100 - top, (b.height / baseH) * 100)) : 2.5;
            return (
              <>
                <div
                  data-testid="agent-cursor-overlay"
                  aria-label={b.method ? `Last agent action: ${b.method}` : "Last agent action"}
                  className="pointer-events-none absolute z-[3] rounded-md border-2 border-emerald-400/90 bg-emerald-400/15 shadow-[0_0_14px_rgba(52,211,153,0.45)] transition-all duration-150"
                  style={{ left: `${left}%`, top: `${top}%`, width: `${w}%`, height: `${h}%` }}
                />
                {lensEnabled && (
                  <div
                    data-testid="agent-lens-loupe"
                    className="pointer-events-none absolute bottom-4 right-4 z-[3] flex flex-col items-center gap-1 rounded-2xl border border-emerald-400/50 bg-surface/90 p-1.5 shadow-[0_12px_36px_rgba(0,0,0,0.5)] backdrop-blur-md"
                  >
                    <div className="relative h-20 w-20 overflow-hidden rounded-xl border border-line bg-black/70">
                      <canvas ref={lensCanvasRef} width={80} height={80} className="h-full w-full" />
                      <div className="pointer-events-none absolute inset-x-0 top-1/2 h-px bg-emerald-400/70" />
                      <div className="pointer-events-none absolute inset-y-0 left-1/2 w-px bg-emerald-400/70" />
                    </div>
                    <span className="text-[0.55rem] font-medium text-emerald-300">
                      {b.method || "target"} ({Math.round(b.x)}, {Math.round(b.y)})
                    </span>
                  </div>
                )}
              </>
            );
          })()}
          {capturing && (
            <div className="pointer-events-none absolute right-3 top-[4.2rem] z-[3] rounded-full bg-surface/95 px-2.5 py-1 text-[0.62rem] text-muted backdrop-blur-sm">
              Updating…
            </div>
          )}
          {!controlling && (waitingOnAgent || state.agentBound) ? (
            <button type="button" className={cn("stage-chip absolute bottom-4 left-4 z-[3]", runStatus === "running" && "is-live")} onClick={() => setDriver("you")}>
              <span className="h-1.5 w-1.5 shrink-0 animate-pulse rounded-full bg-emerald-400" />
              <span className="truncate text-[0.65rem]">{statusLine}</span>
            </button>
          ) : null}
          {state.interruptionReason && <div role="status" className="absolute left-3 right-3 top-3 z-[4] rounded-xl border border-amber-400/30 bg-surface/95 p-3 text-sm text-ink">
            <p>{state.interruptionReason === "human_input" ? "Paused because you used the mouse or keyboard." : state.interruptionReason === "screen_locked" ? "Paused because your Mac screen is locked. Unlock your Mac, then return control." : state.interruptionReason === "monitor_unavailable" ? "Paused because input monitoring is unavailable. Check macOS permissions or Secure Input." : "Computer connection interrupted. Previous input will not be replayed."}</p>
            <div className="mt-2 flex gap-2"><button className="stage-chip" onClick={() => setDriver("agent")}>Return control to agent</button><button className="stage-chip" onClick={() => setDriver("you")}>Resume manual control</button>
            {state.interruptionReason === "monitor_unavailable" && <button className="stage-chip" onClick={() => void requestScreenPermission("input_monitoring")}>Enable Input Monitoring</button>}</div>
          </div>}
          {state.backgroundTargetInUse && !state.interruptionReason && <div role="status" className="absolute left-3 right-3 top-3 z-[4] rounded-xl border border-amber-400/30 bg-surface/95 p-3 text-sm text-ink">
            <p>The target window is in use. Switch to another window so the agent can observe it again.</p>
          </div>}
          {controlling && state.canControl === false && <div className="absolute bottom-4 left-4 right-4 rounded-xl bg-surface/95 p-3 text-sm text-ink">{state.inputAuthorized === false ? "Agent access is disabled. Enable agent control, then choose Agent." : "You have control on your Mac. Choose Agent to return control."}</div>}
          {controlling && state.canControl !== false && (!hostedLinux || !!liveFrame?.id) ? (
            <div className="absolute inset-x-0 bottom-12 z-[3] flex justify-center bg-gradient-to-t from-black/75 via-black/25 to-transparent p-4 pt-10">
              <div className="flex w-full max-w-xl items-center gap-0.5 rounded-full border border-line bg-surface/95 p-1 shadow-[0_18px_50px_rgba(0,0,0,0.38)] backdrop-blur-[22px]">
                {state.runtime === "rust" && <button type="button" className="stage-icon-btn text-[0.68rem]" onClick={()=>void call("refresh",{})} title="Refresh selected window">Refresh view</button>}
                <input
                  className="min-w-0 flex-1 bg-transparent px-3 py-1.5 text-[0.72rem] text-ink outline-none placeholder:text-muted"
                  value={text}
                  onChange={(e) => setText(e.target.value)}
                  onKeyDown={(e) => { if (e.key === "Enter" && text) { const submitted=text;void call("action", { action: "type", text:submitted }).then(ok=>{if(ok)setText(current=>current===submitted ? "" : current)}); } }}
                  placeholder="Type into the app…"
                />
                {!hostedLinux && <button type="button" className="stage-icon-btn text-[0.68rem] font-semibold" onClick={() => void call("action", { action: "focus" })} title="Focus selected window">Focus</button>}
                {hostedLinux && <button type="button" className="stage-icon-btn text-[0.68rem] font-semibold" onClick={() => void call("action", { action: "terminal" })}>Terminal</button>}
                <button type="button" className="stage-icon-btn text-[0.68rem] font-semibold" onClick={() => void call("action", { action: "key", key: "return" })} title="Return">↵</button>
                <button type="button" className="stage-icon-btn text-[0.62rem] font-semibold" onClick={() => void call("action", { action: "key", key: "escape" })} title="Escape">Esc</button>
              </div>
            </div>
          ) : null}
          {inputError && <div role="alert" className="absolute bottom-20 left-3 right-3 z-[4] rounded-lg bg-red-950/95 p-3 text-sm text-red-100">{inputError}</div>}
          {hasPreview && previewError && !(state.agentBound && /browser/i.test(error)) && (
            <div className="absolute bottom-16 left-3 right-3 z-[3] rounded-lg bg-red-950/85 px-2 py-1.5 text-[0.65rem] text-red-200">{error}</div>
          )}
        </div>
      </StageWindow>
    </section>
  );
}
