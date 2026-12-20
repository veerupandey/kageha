import { useEffect, useRef, useState, type ReactNode } from "react";
import * as Popover from "@radix-ui/react-popover";
import { AlertCircle, AudioLines, ChevronDown, Mic, MicOff, Pause, Play, SlidersHorizontal, Sparkles, X } from "lucide-react";
import { useAppStore } from "../../store/appStore";

const PREFS_KEY = "kageha.livePrefs.v1";
const PRESETS = {
  gemini: ["gemini-4-live", "gemini-3.8-live"],
  openai: ["gpt-realtime-2.1", "gpt-realtime-2.1-mini", "gpt-realtime"],
} as const;
const SCOPES = [["main", "Main"], ["all", "All"], ["window", "Window"]] as const;
const PROVIDERS = [["gemini", "Gemini Live"], ["openai", "OpenAI Realtime"]] as const;
const SCOPE_LABEL: Record<string, string> = Object.fromEntries(SCOPES);
const STATES: Record<string, [string, string]> = {
  connecting: ["Connecting…", "bg-[var(--text-muted)]"],
  listening: ["Listening", "bg-sky-400"],
  speaking: ["Speaking", "bg-[var(--chart-5)]"],
  working: ["Working", "bg-[var(--accent)]"],
  yielding: ["Yielding…", "bg-amber-400"],
  reconnecting: ["Reconnecting…", "bg-amber-400"],
  pausing: ["Pausing…", "bg-amber-400"],
  paused: ["Paused", "bg-amber-500"],
};
const WAVE_WEIGHTS = [0.55, 0.85, 1, 0.85, 0.55] as const;
const EQ_BARS = [["h-2.5", "0ms"], ["h-3", "180ms"], ["h-2", "360ms"]] as const;
const ICON_BTN = "flex h-7 w-7 items-center justify-center rounded-full text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]";

type Metrics = Record<"frame_ms" | "act_ms" | "override_ms", number | null>;
interface LivePrefs {
  provider: "gemini" | "openai";
  model: string;
  scope: "main" | "all" | "window";
  systemAudio: boolean;
  useWebRTC: boolean;
  micMuted: boolean;
  hudCaptions: boolean;
}
const DEFAULT_PREFS: LivePrefs = { provider: "gemini", model: "", scope: "main", systemAudio: false, useWebRTC: false, micMuted: false, hudCaptions: true };
const canUseSystemAudio = (p: LivePrefs) => p.scope !== "window" && !(p.provider === "openai" && p.useWebRTC);
const liveWsUrl = (q: URLSearchParams) => `${location.protocol === "https:" ? "wss:" : "ws:"}//${location.host}/api/live/ws?${q}`;

function loadPrefs(): LivePrefs {
  try {
    const r = JSON.parse(localStorage.getItem(PREFS_KEY) || "null") as Partial<LivePrefs> | null;
    if (!r || typeof r !== "object") return DEFAULT_PREFS;
    return {
      provider: r.provider === "openai" ? "openai" : "gemini",
      model: typeof r.model === "string" ? r.model.slice(0, 256) : "",
      scope: r.scope === "all" || r.scope === "window" ? r.scope : "main",
      systemAudio: Boolean(r.systemAudio),
      useWebRTC: Boolean(r.useWebRTC),
      micMuted: Boolean(r.micMuted),
      hudCaptions: r.hudCaptions !== false,
    };
  } catch { return DEFAULT_PREFS; }
}

function speechStats(d: Float32Array) {
  let sq = 0, zc = 0;
  for (let i = 0; i < d.length; i++) {
    sq += d[i] * d[i];
    if (i > 0 && (d[i - 1] >= 0) !== (d[i] >= 0)) zc++;
  }
  return { energy: d.length ? sq / d.length : 0, zcr: d.length > 1 ? zc / (d.length - 1) : 0 };
}

function resampleLinear(input: Float32Array, fromRate: number, toRate: number): Float32Array {
  if (!fromRate || fromRate === toRate || !input.length) return input;
  const ratio = fromRate / toRate, out = new Float32Array(Math.max(1, Math.round(input.length / ratio)));
  for (let i = 0; i < out.length; i++) {
    const pos = i * ratio, idx = Math.floor(pos), frac = pos - idx;
    out[i] = input[Math.min(idx, input.length - 1)] * (1 - frac) + input[Math.min(idx + 1, input.length - 1)] * frac;
  }
  return out;
}

export function useLiveSession(chat: string | null, enabled: boolean) {
  const [prefs, setPrefs] = useState<LivePrefs>(loadPrefs);
  const [state, setState] = useState("off");
  const [speaking, setSpeaking] = useState(false);
  const [error, setError] = useState("");
  const [caption, setCaption] = useState("");
  const [metrics, setMetrics] = useState<Metrics>();
  const [visualState, setVisualState] = useState<"idle" | "updating">("idle");
  const selectedBlockId = useAppStore((s) => s.selectedCanvasCardId);
  const levelRef = useRef({ mic: 0, agent: 0 });
  const micMutedRef = useRef(prefs.micMuted);
  const hudRef = useRef(prefs.hudCaptions);
  const focusedRef = useRef(false);
  const pendingText = useRef(0);
  const conn = useRef<WebSocket | null>(null);
  const dcRef = useRef<RTCDataChannel | null>(null);
  const cleanup = useRef<(reason?: string) => void>(() => {});

  const updatePrefs = (patch: Partial<LivePrefs>) => {
    if (patch.hudCaptions !== undefined) { hudRef.current = patch.hudCaptions; send({ hud_captions: patch.hudCaptions }); }
    setPrefs((cur) => {
      const next = { ...cur, ...patch };
      micMutedRef.current = next.micMuted; hudRef.current = next.hudCaptions;
      try { localStorage.setItem(PREFS_KEY, JSON.stringify(next)); } catch { /* ignore */ }
      return next;
    });
  };

  const send = (m: string | object) => {
    if (conn.current?.readyState !== WebSocket.OPEN) return false;
    conn.current.send(typeof m === "string" ? m : JSON.stringify(m));
    return true;
  };
  const sendDC = (m: object) => {
    if (dcRef.current?.readyState !== "open") return false;
    dcRef.current.send(JSON.stringify(m));
    return true;
  };

  useEffect(() => {
    const syncFocus = () => send({ focused: document.hasFocus() && focusedRef.current });
    window.addEventListener("blur", syncFocus);
    window.addEventListener("focus", syncFocus);
    return () => { window.removeEventListener("blur", syncFocus); window.removeEventListener("focus", syncFocus); };
  }, []);

  useEffect(() => {
    cleanup.current();
    setState("off"); setSpeaking(false); setError(""); setCaption(""); setMetrics(undefined); setVisualState("idle");
    levelRef.current = { mic: 0, agent: 0 };
    return () => cleanup.current();
  }, [chat, enabled]);

  useEffect(() => {
    if (state !== "listening" && state !== "working" && state !== "yielding") return;
    send({ select_block: selectedBlockId ? { block_id: selectedBlockId } : null });
  }, [selectedBlockId, state]);

  const handleVisualEvent = (ev: { visual?: string; changed?: unknown }) => {
    if (ev.visual === "updating") {
      setVisualState("updating");
    } else if (ev.visual === "ready") {
      setVisualState("idle");
      useAppStore.setState((s) => ({
        artifactVersion: s.artifactVersion + 1,
        inspectorOpen: true,
        inspectorTab: "canvas",
        ...(Array.isArray(ev.changed) ? { changedCanvasCardIds: ev.changed.filter((x): x is string => typeof x === "string") } : {}),
      }));
    } else if (ev.visual === "idle") {
      setVisualState("idle");
    }
  };

  async function startWebRTC(stream: MediaStream, query: URLSearchParams, isClosed: () => boolean) {
    const res = await fetch("/api/live/webrtc-session", {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ session_id: chat, model: prefs.model.trim() || undefined }),
    });
    if (!res.ok) throw new Error((await res.json().catch(() => ({}))).error || `Mint failed (${res.status})`);
    const { client_secret, call_url } = await res.json();
    if (isClosed()) return false;

    const pc = new RTCPeerConnection();
    const audioEl = Object.assign(document.createElement("audio"), { autoplay: true });
    pc.ontrack = (e) => { audioEl.srcObject = e.streams[0]; };
    stream.getTracks().forEach((t) => pc.addTrack(t, stream));
    const dc = (dcRef.current = pc.createDataChannel("oai-events"));
    query.set("transport", "webrtc");
    const ws = (conn.current = new WebSocket(liveWsUrl(query)));
    ws.onopen = () => ws.send(JSON.stringify({ hud_captions: hudRef.current }));
    const prevStop = cleanup.current;
    cleanup.current = (r = "Live session closed") => {
      dcRef.current = null;
      try { dc.close(); pc.close(); } catch { /* noop */ }
      audioEl.srcObject = null;
      prevStop(r);
    };

    let buf = "", lastCapSent = 0;
    dc.onmessage = ({ data }) => {
      if (isClosed()) return;
      try {
        const ev = JSON.parse(data);
        if (ev.type === "response.output_audio_transcript.delta" && ev.delta) {
          buf += ev.delta;
          if (!pendingText.current) setCaption("Agent · " + buf);
          const now = Date.now();
          if (hudRef.current && now - lastCapSent >= 140 && conn.current?.bufferedAmount === 0) {
            lastCapSent = now;
            send({ live_caption: { role: "assistant", text: Array.from(buf).slice(-220).join("") } });
          }
        } else if (ev.type === "response.output_audio_transcript.done") {
          const text = (ev.transcript || buf).trim();
          buf = ""; lastCapSent = 0;
          if (text) {
            if (!pendingText.current) setCaption("Agent · " + text);
            send({ save_transcript: { role: "assistant", text, id: ev.item_id } });
          }
        } else if (ev.type === "conversation.item.input_audio_transcription.completed" && ev.transcript) {
          setCaption("You · " + ev.transcript);
          send({ save_transcript: { role: "user", text: ev.transcript, id: ev.item_id } });
        } else if (ev.type === "response.done" && ev.response?.status === "completed") {
          const calls = (ev.response.output || [])
            .filter((x: { type: string }) => x.type === "function_call")
            .map((x: { call_id: string; name: string; arguments?: string }) => ({ id: x.call_id, name: x.name, arguments: JSON.parse(x.arguments || "{}") }));
          if (calls.length) send({ tool_calls: calls });
        }
      } catch { /* ignore */ }
    };
    ws.onclose = (ev) => {
      if (isClosed()) return;
      cleanup.current(); setState("off");
      setError((p) => p || `Live bridge closed (${ev.code}) ${ev.reason}`.trim());
    };
    ws.onmessage = ({ data }) => {
      if (isClosed()) return;
      const ev = JSON.parse(data);
      if (ev.metrics) setMetrics(ev.metrics);
      if (ev.error) setError(ev.error);
      if (ev.visual) handleVisualEvent(ev);
      if (ev.state) setState(ev.state);
      if (ev.bridge_cancel) sendDC({ type: "response.cancel" });
      if (ev.bridge_frame?.data) {
        sendDC({
          type: "conversation.item.create",
          item: {
            type: "message", role: "user",
            content: [
              { type: "input_text", text: `Screen context ${JSON.stringify(ev.bridge_frame.bounds ?? {})}` },
              { type: "input_image", image_url: `data:image/jpeg;base64,${ev.bridge_frame.data}` },
            ],
          },
        });
      }
      if (Array.isArray(ev.bridge_results)) {
        for (const r of ev.bridge_results) sendDC({ type: "conversation.item.create", item: { type: "function_call_output", call_id: r.id, output: JSON.stringify(r.response) } });
        if (ev.bridge_results.some((r: { response?: { cancelled?: boolean } }) => !r.response?.cancelled)) sendDC({ type: "response.create" });
      }
    };

    const offer = await pc.createOffer();
    await pc.setLocalDescription(offer);
    const sdp = await fetch(call_url, { method: "POST", body: offer.sdp, headers: { Authorization: `Bearer ${client_secret}`, "Content-Type": "application/sdp" } });
    if (!sdp.ok) throw new Error(`WebRTC SDP failed (${sdp.status})`);
    await pc.setRemoteDescription({ type: "answer", sdp: await sdp.text() });
    return true;
  }

  async function start() {
    if (!chat || !enabled) return;
    cleanup.current();
    const query = new URLSearchParams({ session_id: chat, provider: prefs.provider, scope: prefs.scope, resume: state === "paused" ? "1" : "0" });
    if (prefs.systemAudio && canUseSystemAudio(prefs)) query.set("system_audio", "1");
    if (prefs.hudCaptions) query.set("hud_captions", "1");
    if (prefs.model.trim()) query.set("model", prefs.model.trim());
    pendingText.current = 0;
    setMetrics(undefined); setState("connecting"); setCaption(""); setError("");

    let stream: MediaStream | undefined;
    let audio: AudioContext | undefined;
    let closed = false, phase = "connecting", next = 0, suppressPlayback = false, vadStreak = 0;
    const ready = () => phase === "listening" || phase === "working" || phase === "yielding";
    const playing = new Set<AudioBufferSourceNode>();
    const flush = () => {
      const had = playing.size > 0;
      playing.forEach((n) => n.stop()); playing.clear(); next = 0; levelRef.current.agent = 0;
      if (had) setSpeaking(false);
    };
    const stopTracks = () => stream?.getTracks().forEach((t) => t.stop());
    const stop = (reason = "Live session closed") => {
      if (closed) return;
      closed = true;
      conn.current?.close(1000, reason);
      conn.current = null;
      levelRef.current = { mic: 0, agent: 0 };
      stopTracks(); flush(); void audio?.close();
    };
    cleanup.current = stop;

    try {
      stream = await navigator.mediaDevices.getUserMedia({ audio: { echoCancellation: true, noiseSuppression: true } });
      if (closed) { stopTracks(); return; }
      if (prefs.provider === "openai" && prefs.useWebRTC && typeof RTCPeerConnection !== "undefined") {
        try { if (await startWebRTC(stream, query, () => closed)) return; } catch { query.delete("transport"); }
      }
      const ctx = (audio = new AudioContext({ sampleRate: 24000 }));
      await ctx.resume();
      await ctx.audioWorklet.addModule("/gemini-live-worklet.js");
      if (closed) return;
      const mic = new AudioWorkletNode(ctx, "gemini-live-capture");
      ctx.createMediaStreamSource(stream).connect(mic);
      const sink = typeof ctx.createGain === "function" ? ctx.createGain() : null;
      if (sink) { sink.gain.value = 0; mic.connect(sink); sink.connect(ctx.destination); } else mic.connect(ctx.destination);
      const ws = (conn.current = new WebSocket(liveWsUrl(query)));
      ws.onopen = () => ws.send(JSON.stringify({ hud_captions: hudRef.current }));
      ws.onclose = (ev) => {
        if (closed) return;
        stop();
        setState(phase === "paused" ? "paused" : "off");
        if (phase !== "paused") setError((p) => p || `Live connection closed (${ev.code}) ${ev.reason}`.trim());
      };
      ws.onmessage = ({ data }) => {
        if (closed) return;
        const ev = JSON.parse(data);
        if (ev.flush) { flush(); suppressPlayback = false; }
        if (ev.typed && pendingText.current) pendingText.current--;
        if (ev.transcript && !pendingText.current) setCaption(`${ev.role === "user" ? "You" : "Agent"} · ${ev.transcript}`);
        if (ev.metrics) setMetrics(ev.metrics);
        if (ev.error) setError(ev.error);
        if (ev.visual) handleVisualEvent(ev);
        if (ev.state && (stream?.active || ev.state === "paused")) {
          phase = ev.state;
          if (phase === "listening") suppressPlayback = false;
          if (phase === "paused") stopTracks();
          setState(phase === "paused" ? "pausing" : phase);
        }
        if (!ready() || suppressPlayback || !ev.audio) return;
        if (ctx.state === "suspended") void ctx.resume();
        const bytes = Uint8Array.from(atob(ev.audio), (c) => c.charCodeAt(0));
        if (bytes.byteLength < 2) return;
        const pcm = new Int16Array(bytes.buffer, 0, bytes.byteLength >> 1);
        const floats = Float32Array.from(pcm, (n) => n / 32768);
        const { energy } = speechStats(floats);
        levelRef.current.agent = Math.max(levelRef.current.agent, Math.min(1, Math.sqrt(energy) * 3.8));
        const src = ctx.createBufferSource();
        src.buffer = ctx.createBuffer(1, pcm.length, 24000);
        src.buffer.copyToChannel(floats, 0);
        src.connect(ctx.destination);
        const wasIdle = playing.size === 0;
        playing.add(src);
        if (wasIdle) setSpeaking(true);
        src.onended = () => {
          playing.delete(src);
          if (!playing.size) { levelRef.current.agent = 0; setSpeaking(false); }
        };
        if (next < ctx.currentTime) next = ctx.currentTime + 0.025;
        src.start(next);
        next += src.buffer.duration;
      };
      const localBargeOnPlayback = prefs.provider === "openai";
      mic.port.onmessage = ({ data }: MessageEvent<Float32Array>) => {
        if (closed || !ready() || micMutedRef.current || ws.readyState !== WebSocket.OPEN) return;
        const pcmFloat = resampleLinear(data, ctx.sampleRate || 24000, 24000);
        const { energy, zcr } = speechStats(pcmFloat);
        levelRef.current.mic = Math.max(levelRef.current.mic * 0.7, Math.min(1, Math.sqrt(energy) * 4.2));
        if (!suppressPlayback && (phase === "working" || (localBargeOnPlayback && playing.size > 0))) {
          vadStreak = energy > 0.006 && zcr >= 0.02 && zcr <= 0.45 ? vadStreak + 1 : 0;
          if (energy > 0.08 || vadStreak >= 5) { vadStreak = 0; suppressPlayback = true; flush(); send({ barge: true }); }
        } else vadStreak = 0;
        if (ws.bufferedAmount < 48000) ws.send(Int16Array.from(pcmFloat, (n) => Math.round(Math.max(-1, Math.min(1, n)) * 32767)));
      };
    } catch (err) {
      if (!closed) { stop(); setState("off"); setError(String(err)); }
    }
  }

  return {
    enabled: Boolean(enabled && chat),
    prefs, updatePrefs, state, speaking, levelRef, error, caption, metrics, visualState, selectedBlockId,
    active: state !== "off" && state !== "paused",
    canSendText: state === "listening" || state === "working" || state === "yielding",
    start,
    end: () => { cleanup.current("Stop"); setState("off"); setError(""); setCaption(""); setVisualState("idle"); },
    pause: () => { send("pause"); },
    toggleMute: () => updatePrefs({ micMuted: !prefs.micMuted }),
    clearError: () => setError(""),
    setFocused: (focused: boolean) => { focusedRef.current = focused; send({ focused: document.hasFocus() && focused }); },
    sendText: (text: string) => {
      const clean = text.trim();
      if (!clean) return false;
      if (sendDC({ type: "conversation.item.create", item: { type: "message", role: "user", content: [{ type: "input_text", text: clean }] } })) {
        sendDC({ type: "response.create" });
        send({ save_transcript: { role: "user", text: clean } });
        setCaption("You · " + clean);
        return true;
      }
      if (!send({ text: clean })) return false;
      pendingText.current++; setCaption("");
      return true;
    },
  };
}

export type LiveSession = ReturnType<typeof useLiveSession>;

function SegGroup<T extends string>({ label, value, options, disabled, onChange }: {
  label: string; value: T; options: readonly (readonly [T, string])[]; disabled: boolean; onChange: (v: T) => void;
}) {
  return (
    <div className="space-y-1.5">
      <span className="text-[11px] font-medium text-[var(--text-muted)]">{label}</span>
      <div className="flex gap-1 rounded-lg bg-[var(--bg-subtle)] p-0.5">
        {options.map(([id, text]) => (
          <button key={id} type="button" disabled={disabled} aria-pressed={value === id} onClick={() => onChange(id)}
            className={`flex-1 rounded-md px-2 py-1 text-xs font-medium transition disabled:opacity-50 ${
              value === id ? "bg-[var(--surface-active)] text-[var(--text)] shadow-xs" : "text-[var(--text-muted)] hover:text-[var(--text)]"
            }`}>
            {text}
          </button>
        ))}
      </div>
    </div>
  );
}

function ToggleRow({ label, on, disabled, onClick }: { label: string; on: boolean; disabled?: boolean; onClick: () => void }) {
  return (
    <button type="button" disabled={disabled} aria-pressed={on} onClick={onClick}
      className={`flex w-full items-center justify-between rounded-md px-2 py-1.5 text-xs transition disabled:opacity-50 ${
        on ? "bg-[var(--accent-soft)] text-[var(--text)]" : "text-[var(--text-secondary)] hover:bg-[var(--surface-hover)]"
      }`}>
      <span>{label}</span>
      <span className="font-medium">{on ? "On" : "Off"}</span>
    </button>
  );
}

function LiveSettingsPopover({ live, trigger }: { live: LiveSession; trigger: ReactNode }) {
  const { prefs, updatePrefs, active, metrics } = live;
  return (
    <Popover.Root>
      <Popover.Trigger asChild>{trigger}</Popover.Trigger>
      <Popover.Portal>
        <Popover.Content side="top" align="end" sideOffset={8} className="z-50 max-h-[min(75vh,var(--radix-popover-content-available-height))] w-72 max-w-[calc(100vw-2rem)] space-y-3 overflow-y-auto rounded-xl border border-[var(--border-strong)] bg-[var(--surface-elevated)] p-3 text-xs shadow-2xl">
          <div className="flex items-center justify-between">
            <span className="text-[11px] font-semibold text-[var(--text)]">Live settings</span>
            <Popover.Close asChild>
              <button type="button" aria-label="Close live settings" className="rounded-md p-0.5 text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
                <X className="h-3.5 w-3.5" />
              </button>
            </Popover.Close>
          </div>
          <SegGroup label="Live provider" value={prefs.provider} options={PROVIDERS} disabled={active} onChange={(provider) => updatePrefs({ provider, model: "" })} />
          <SegGroup label="Screen share" value={prefs.scope} options={SCOPES} disabled={active} onChange={(scope) => updatePrefs({ scope })} />
          <div className="space-y-1.5">
            <label htmlFor="live-model-input" className="text-[11px] font-medium text-[var(--text-muted)]">Model override</label>
            <input id="live-model-input" aria-label="Live model" value={prefs.model} disabled={active} placeholder="Default model" spellCheck={false} maxLength={256}
              onChange={(e) => updatePrefs({ model: e.target.value })}
              className="w-full rounded-lg border border-[var(--border)] bg-[var(--bg-subtle)] px-2.5 py-1.5 text-xs text-[var(--text)] placeholder:text-[var(--text-muted)] focus:border-[var(--accent-ring)] focus:outline-none disabled:opacity-50" />
            <div className="flex flex-wrap gap-1">
              {PRESETS[prefs.provider].map((id) => (
                <button key={id} type="button" disabled={active} onClick={() => updatePrefs({ model: prefs.model === id ? "" : id })}
                  className={`rounded-md border px-1.5 py-0.5 font-mono text-[11px] transition disabled:opacity-50 ${
                    prefs.model === id ? "border-[var(--accent-ring)] bg-[var(--accent-soft)] text-[var(--accent)]" : "border-[var(--border)] text-[var(--text-muted)] hover:text-[var(--text)]"
                  }`}>
                  {id}
                </button>
              ))}
            </div>
          </div>
          <div className="space-y-1 border-t border-[var(--border)] pt-2">
            <ToggleRow label="Start muted / Mic mute" on={prefs.micMuted} onClick={live.toggleMute} />
            <ToggleRow label="Desktop HUD captions" on={prefs.hudCaptions} onClick={() => updatePrefs({ hudCaptions: !prefs.hudCaptions })} />
            {canUseSystemAudio(prefs) && <ToggleRow label="System audio" on={prefs.systemAudio} disabled={active} onClick={() => updatePrefs({ systemAudio: !prefs.systemAudio })} />}
            {prefs.provider === "openai" && <ToggleRow label="WebRTC direct audio" on={prefs.useWebRTC} disabled={active} onClick={() => updatePrefs({ useWebRTC: !prefs.useWebRTC })} />}
          </div>
          {metrics && (
            <div className="border-t border-[var(--border)] pt-2 font-mono text-[11px] tabular-nums text-[var(--text-muted)]">
              Frame {metrics.frame_ms ?? "–"} · Act {metrics.act_ms ?? "–"} · Override {metrics.override_ms ?? "–"} ms
            </div>
          )}
        </Popover.Content>
      </Popover.Portal>
    </Popover.Root>
  );
}

function LiveWave({ live, mode }: { live: LiveSession; mode: string }) {
  const barsRef = useRef<Array<HTMLSpanElement | null>>([]);
  useEffect(() => {
    if (!live.active || typeof requestAnimationFrame !== "function") return;
    let raf = 0, smooth = 0;
    const tick = (t: number) => {
      const lv = live.levelRef.current;
      const peak = mode === "speaking" ? Math.max(lv.agent, 0.32) : mode === "working" ? 0.5 : lv.mic;
      lv.mic *= 0.88; lv.agent *= 0.92;
      smooth += (peak - smooth) * 0.28;
      WAVE_WEIGHTS.forEach((w, i) => {
        const el = barsRef.current[i];
        if (!el) return;
        const osc = 0.5 + 0.5 * Math.sin(t * (mode === "speaking" ? 0.011 : 0.006) + i * 1.15);
        const h = Math.min(1, Math.max(0.22, (0.18 + smooth * 0.85) * w * (0.55 + 0.45 * osc)));
        el.style.transform = `scaleY(${h.toFixed(3)})`;
      });
      raf = requestAnimationFrame(tick);
    };
    raf = requestAnimationFrame(tick);
    return () => cancelAnimationFrame(raf);
  }, [live.active, live.levelRef, mode]);
  const color = mode === "speaking" ? "bg-[var(--chart-5)]" : mode === "working" ? "bg-[var(--accent)]"
    : mode === "yielding" || mode === "reconnecting" ? "bg-amber-400" : "bg-sky-400";
  return (
    <span aria-hidden="true" className="inline-flex h-3.5 items-center gap-[2.5px]">
      {WAVE_WEIGHTS.map((_, i) => (
        <span key={i} ref={(el) => { barsRef.current[i] = el; }}
          className={`h-full w-[2px] origin-center rounded-full transition-colors duration-200 ${color}`}
          style={{ transform: "scaleY(0.3)" }} />
      ))}
    </span>
  );
}

export function LiveStatusStrip({ live }: { live: LiveSession }) {
  const captionRef = useRef<HTMLDivElement>(null);
  useEffect(() => { if (captionRef.current) captionRef.current.scrollTop = captionRef.current.scrollHeight; }, [live.caption]);
  if (!live.enabled || (live.state === "off" && !live.error)) return null;
  const mode = live.speaking && live.state === "listening" ? "speaking" : live.state;
  const [label, dot] = STATES[mode] ?? [mode, "bg-current"];
  const provider = live.prefs.provider === "openai" ? (live.prefs.useWebRTC ? "OpenAI WebRTC" : "OpenAI Live") : "Gemini Live";
  const showHalo = live.active && mode !== "pausing";
  return (
    <div role="status" className={`kageha-fade-in relative overflow-hidden rounded-t-xl border-b px-3.5 py-2 text-xs ${
      live.error ? "border-[var(--danger)]/20 bg-[var(--danger-soft)]/60 text-[var(--danger)]" : "border-[var(--border)]/60 text-[var(--text-secondary)]"
    }`}>
      {!live.error && live.active && (
        <div aria-hidden="true" data-mode={mode} className="kageha-live-ribbon pointer-events-none absolute inset-x-0 top-0 h-[2px] opacity-90" />
      )}
      <div className="flex items-center gap-2">
        {live.error ? (
          <>
            <AlertCircle aria-hidden="true" className="h-3.5 w-3.5 shrink-0 text-[var(--danger)]" />
            <span className="min-w-0 flex-1 break-words font-medium leading-snug" title={live.error}>{live.error}</span>
            <button type="button" aria-label="Dismiss live error" onClick={live.clearError} className="shrink-0 rounded-md p-1 text-[var(--danger)]/75 transition hover:bg-[var(--danger)]/15 hover:text-[var(--danger)]"><X className="h-3.5 w-3.5" /></button>
          </>
        ) : (
          <>
            <span className="inline-flex shrink-0 items-center gap-1.5 font-medium text-[var(--text)]">
              <span className={`relative size-1.5 rounded-full transition-colors duration-200 ${dot}`}>
                {showHalo && <span className="kageha-live-halo absolute inset-0 rounded-full bg-inherit" />}
              </span>
              {label}
            </span>
            {live.active && <LiveWave live={live} mode={mode} />}
            <span className="min-w-0 flex-1 truncate text-[var(--text-muted)]">· {provider} · {SCOPE_LABEL[live.prefs.scope]}</span>
            {live.active && live.visualState === "updating" && (
              <span className="inline-flex shrink-0 items-center gap-1 rounded-full bg-[var(--accent-soft)] px-2 py-0.5 text-[11px] font-medium text-[var(--accent)]">
                <Sparkles aria-hidden="true" className="h-3 w-3 animate-pulse" />
                Updating canvas
              </span>
            )}
            {live.active && live.selectedBlockId && (
              <span className="hidden max-w-28 shrink-0 items-center truncate rounded-full border border-[var(--accent-ring)]/60 bg-[var(--accent-soft)]/60 px-2 py-0.5 font-mono text-[10px] text-[var(--accent)] sm:inline-flex" title={`Pointed canvas block: ${live.selectedBlockId}`}>
                #{live.selectedBlockId}
              </span>
            )}
            <LiveSettingsPopover live={live} trigger={
              <button type="button" aria-label="Live settings" title="Live settings & latency" className="ml-auto shrink-0 rounded p-0.5 text-[var(--text-muted)] hover:bg-[var(--surface-hover)] hover:text-[var(--text)]"><SlidersHorizontal className="h-3 w-3" /></button>
            } />
          </>
        )}
      </div>
      {!live.error && live.caption && (
        <div ref={captionRef} className="kageha-fade-in mt-1 max-h-20 overflow-y-auto break-words leading-relaxed text-[var(--text-secondary)]">{live.caption}</div>
      )}
    </div>
  );
}

export function LiveFooterControls({ live }: { live: LiveSession }) {
  if (!live.enabled) return null;
  if (live.state === "off") {
    const provider = live.prefs.provider === "openai" ? "OpenAI Realtime" : "Gemini Live";
    return (
      <div className="inline-flex h-7 items-center rounded-md border border-[var(--border)] bg-[var(--bg-subtle)]/60">
        <button type="button" onClick={() => void live.start()} title={`Start Live · ${provider} (${SCOPE_LABEL[live.prefs.scope]} display)`} aria-label="Start live session"
          className="inline-flex h-full items-center gap-1 rounded-l-md px-2 text-[13px] text-[var(--text-secondary)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
          <AudioLines className="h-3.5 w-3.5 text-[var(--accent)]" />
          <span className="hidden sm:inline">Live</span>
        </button>
        <LiveSettingsPopover live={live} trigger={
          <button type="button" title="Live settings" aria-label="Live settings"
            className="flex h-full w-5 items-center justify-center rounded-r-md border-l border-[var(--border)] text-[var(--text-muted)] transition hover:bg-[var(--surface-hover)] hover:text-[var(--text)]">
            <ChevronDown className="h-3 w-3" />
          </button>
        } />
      </div>
    );
  }
  if (live.state === "paused") {
    return (
      <>
        <button type="button" onClick={() => void live.start()} title="Resume live session" aria-label="Resume live session"
          className="inline-flex h-7 items-center gap-1 rounded-md bg-[var(--accent-soft)] px-2.5 text-[13px] font-medium text-[var(--accent)] transition hover:bg-[var(--accent)] hover:text-[var(--bg)]">
          <Play className="h-3 w-3 fill-current" /><span>Resume</span>
        </button>
        <button type="button" onClick={live.end} title="End live session" aria-label="End live session" className={ICON_BTN}>
          <X className="h-3.5 w-3.5" />
        </button>
      </>
    );
  }
  const muteLabel = live.prefs.micMuted ? "Unmute microphone" : "Mute microphone";
  const endLabel = live.state === "connecting" ? "Cancel live session" : "End live session";
  return (
    <>
      <button type="button" aria-pressed={live.prefs.micMuted} aria-label={muteLabel} title={muteLabel} onClick={live.toggleMute}
        className={live.prefs.micMuted ? "flex h-7 w-7 items-center justify-center rounded-full bg-[var(--danger)]/15 text-[var(--danger)] transition hover:bg-[var(--danger)]/25" : ICON_BTN}>
        {live.prefs.micMuted ? <MicOff className="h-3.5 w-3.5" /> : <Mic className="h-3.5 w-3.5" />}
      </button>
      {live.canSendText && (
        <button type="button" onClick={live.pause} title="Pause live session" aria-label="Pause live session" className={ICON_BTN}>
          <Pause className="h-3.5 w-3.5" />
        </button>
      )}
      <button type="button" onClick={live.end} title={endLabel} aria-label={endLabel}
        className="inline-flex h-7 items-center gap-1.5 rounded-full bg-[var(--accent)] px-2.5 text-[13px] font-medium text-[var(--bg)] transition hover:bg-[var(--accent-strong)]">
        <span aria-hidden="true" className="inline-flex h-3 items-center gap-[2px]">
          {EQ_BARS.map(([h, delay]) => <span key={delay} className={`kageha-eq-bar ${h} w-[2px] rounded-full bg-current motion-reduce:animate-none`} style={{ animationDelay: delay }} />)}
        </span>
        <span>{live.state === "connecting" ? "Cancel" : "End"}</span>
      </button>
    </>
  );
}
