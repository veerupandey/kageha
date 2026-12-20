import { watchStreamRecovery } from "./streamRecovery";
import type { AnsweredQuestionGroup, ApprovalRequest, SessionDetail, TaskPlan, ToolCall, UiCommand, WorkerJob } from "./types";

interface SessionStreamCallbacks {
  onSnapshot?: (data: {
    sequence: number;
    workers?: WorkerJob[];
    live?: SessionDetail;
  }) => void;
  onTextDelta?: (chunk: string, turnId?: string) => void;
  onDiscardText?: (turnId?: string) => void;
  onThinkingDelta?: (chunk: string, turnId?: string) => void;
  onSetThinking?: (text: string, turnId?: string) => void;
  onProgressNote?: (text: string, step: number | undefined, turnId?: string) => void;
  onActivity?: (label: string | null, turnId?: string) => void;
  onToolCard?: (card: ToolCall, turnId?: string) => void;
  onTaskPlan?: (plan: TaskPlan) => void;
  onApproval?: (approval: ApprovalRequest) => void;
  onApprovalResolved?: (approvalId: string, summary?: AnsweredQuestionGroup, turnId?: string) => void;
  onApprovalsReplayed?: (changes: ReadonlyMap<string, ApprovalRequest | null>) => void;
  onWorkers?: (workers: WorkerJob[], delta?: boolean, replay?: boolean) => void;
  onBrowserHandoff?: (handoff: Record<string, unknown> | null) => void;
  onComputerHandoff?: (handoff: Record<string, unknown> | null) => void;
  onArtifactChanged?: (payload: Record<string, unknown>, turnId?: string, replay?: boolean) => void;
  onInlineWidget?: (turnId: string, payload?: Record<string, unknown>) => void;
  onUiCommand?: (command: UiCommand, turnId?: string, replay?: boolean) => void;
  onUiCommandCursor?: (seq: number) => void;
  onBudget?: (payload: Record<string, unknown>, turnId: string | undefined, seq: number) => void;
  onWarning?: (kind: string, payload: Record<string, unknown>, turnId?: string) => void;
  onUserInject?: (message: string, messageId?: string, turnId?: string, attachments?: string[]) => void;
  onSessionCloseFinished?: () => void;
  onDone?: (payload: Record<string, unknown>, turnId?: string) => void;
  onCursor?: (seq: number) => void;
}

function record(value: unknown): Record<string, unknown> {
  return value && typeof value === "object" && !Array.isArray(value) ? value as Record<string, unknown> : {};
}

function asAnsweredQuestionGroup(value: unknown): AnsweredQuestionGroup | undefined {
  if (!value || typeof value !== "object" || Array.isArray(value)) return undefined;
  const obj = value as Record<string, unknown>;
  if (typeof obj.id !== "string" || !Array.isArray(obj.items)) return undefined;
  return obj as unknown as AnsweredQuestionGroup;
}

export function formatActivityLabel(base: string | null | undefined, detail: string | null = null, sep = " — "): string | null {
  const unique = [...new Set(
    [base, detail]
      .flatMap((value) => (typeof value === "string" ? value.split(/\s+[—·]\s+/) : []))
      .map((part) => part.trim())
      .filter(Boolean),
  )];
  return unique.length > 0 ? unique.join(sep) : null;
}

function workerJob(value: unknown, jobId?: unknown, activity?: unknown, childSession?: unknown): WorkerJob[] {
  const raw = record(value);
  const id = jobId ?? raw.job_id ?? raw.id;
  if (typeof id !== "string" || !id) return [];
  const child = raw.child_chat ?? raw.session_id ?? childSession;
  const parent = raw.parent_chat ?? raw.parent_session;
  const approval = raw.pending_approval === undefined ? raw.question : raw.pending_approval;
  const label = raw.title ?? raw.label;
  const app = record(approval);
  return [{
    ...raw,
    id,
    ...(typeof label === "string" ? { title: label } : {}),
    ...(typeof child === "string" ? { child_chat: child } : {}),
    ...(typeof parent === "string" ? { parent_chat: parent } : {}),
    ...(approval === null ? { pending_approval: null } : {}),
    ...(typeof app.approval_id === "string" ? {
      pending_approval: {
        action: typeof app.action === "string" ? app.action : undefined,
        approval_id: app.approval_id,
        detail: String(app.detail ?? app.question ?? ""),
      },
    } : {}),
    ...(activity && typeof activity === "object" ? { activity: record(activity) } : {}),
  }];
}

/**
 * Single resumable per-session SSE client (`GET /api/sessions/:id/live/stream`).
 * Batches high-frequency token deltas per animation frame (~60fps) to eliminate
 * per-chunk React/Zustand thrashing.
 */
export class SessionStream {
  private sessionId: string;
  private cursor: number;
  private callbacks: SessionStreamCallbacks;
  private controller: AbortController | null = null;
  private stopped = false;
  private lastByteAt = 0;
  private uiCommandCursor: number;
  private renderedTurns: Set<string>;
  private warnings = new Set<string>();
  private snapshotWatermark = 0;
  private snapshotHasWorkers = false;
  private snapshotLive: SessionDetail | undefined;
  private replayedApprovals = new Map<string, ApprovalRequest | null>();
  private retryDelayMs = 800;
  private unwatch?: () => void;
  private retryTimer: number | null = null;

  // rAF delta coalescing buffers
  private pendingText = "";
  private pendingThinking = "";
  private pendingCursor: number | null = null;
  private pendingTurnId: string | undefined;
  private lastTextTurnId: string | undefined;
  private lastTextItemId: string | null = null;
  private hasEmittedText = false;
  private lastReasoningTurnId: string | undefined;
  private lastReasoningItemId: string | null = null;
  private hasEmittedReasoning = false;
  private rafId: number | null = null;

  constructor(sessionId: string, afterSequence: number, callbacks: SessionStreamCallbacks, uiCommandCursor = 0, renderedTurns: string[] = []) {
    this.sessionId = sessionId;
    this.cursor = Math.max(0, afterSequence);
    this.callbacks = callbacks;
    this.uiCommandCursor = uiCommandCursor;
    this.renderedTurns = new Set(renderedTurns);
  }

  start(includeLive = true, fromSnapshot = false) {
    this.stopped = false;
    this.unwatch ??= watchStreamRecovery((reason) => {
      // Idle sessions send heartbeat comments every second. Check bytes,
      // including comments, so quiet conversations stay connected.
      if (this.retryTimer !== null) {
        if (reason === "tick") return;
        window.clearTimeout(this.retryTimer);
      } else if (reason !== "resume" && Date.now() - this.lastByteAt < 15_000) {
        return;
      }
      this.retryTimer = null;
      this.retryDelayMs = 800;
      this.flushDeltas();
      void this.connect(true);
    });
    void this.connect(includeLive, fromSnapshot);
  }

  stop() {
    this.stopped = true;
    this.unwatch?.();
    this.unwatch = undefined;
    if (this.retryTimer !== null) {
      window.clearTimeout(this.retryTimer);
      this.retryTimer = null;
    }
    if (this.rafId !== null) {
      window.cancelAnimationFrame(this.rafId);
      this.rafId = null;
    }
    this.flushDeltas();
    this.flushApprovals();
    this.controller?.abort();
    this.controller = null;
  }

  private scheduleFlush() {
    if (this.rafId !== null) return;
    const schedule =
      typeof window !== "undefined" && typeof window.requestAnimationFrame === "function"
        ? window.requestAnimationFrame.bind(window)
        : (cb: FrameRequestCallback) => window.setTimeout(() => cb(performance.now()), 16);
    this.rafId = schedule(() => {
      this.rafId = null;
      this.flushDeltas();
    });
  }

  private flushCursor() {
    if (this.pendingCursor !== null) {
      const seq = this.pendingCursor;
      this.pendingCursor = null;
      this.callbacks.onCursor?.(seq);
    }
  }

  private flushDeltas() {
    this.flushCursor();
    if (this.pendingText) {
      const text = this.pendingText;
      this.pendingText = "";
      this.callbacks.onTextDelta?.(text, this.pendingTurnId);
    }
    if (this.pendingThinking) {
      const thinking = this.pendingThinking;
      this.pendingThinking = "";
      this.callbacks.onThinkingDelta?.(thinking, this.pendingTurnId);
    }
  }

  private resetTextBoundary() {
    this.flushDeltas();
    this.lastTextItemId = null;
    this.hasEmittedText = false;
  }

  private flushApprovals() {
    if (!this.replayedApprovals.size) return;
    const changes = this.replayedApprovals;
    this.replayedApprovals = new Map();
    if (this.callbacks.onApprovalsReplayed) this.callbacks.onApprovalsReplayed(changes);
    else for (const [id, approval] of changes) {
      if (approval) this.callbacks.onApproval?.(approval);
      else this.callbacks.onApprovalResolved?.(id);
    }
  }

  private async connect(includeLive: boolean, fromSnapshot = false) {
    if (this.stopped) return;
    this.controller?.abort();
    const ctrl = new AbortController();
    this.controller = ctrl;
    this.lastByteAt = Date.now();

    const qs = new URLSearchParams();
    qs.set("after_sequence", String(this.cursor));
    qs.set("include_live", includeLive ? "1" : "0");
    if (fromSnapshot && this.cursor === 0) qs.set("from_snapshot", "1");

    try {
      const res = await fetch(
        `/api/sessions/${encodeURIComponent(this.sessionId)}/live/stream?${qs}`,
        {
          credentials: "same-origin",
          headers: { Accept: "text/event-stream" },
          signal: ctrl.signal,
        },
      );
      if (ctrl.signal.aborted) return;
      if (!res.ok || !res.body) {
        throw new Error(`Session stream failed (${res.status})`);
      }
      this.retryDelayMs = 800;

      const reader = res.body.getReader();
      const decoder = new TextDecoder();
      let buffer = "";
      let eventName = "message";
      let dataLines: string[] = [];

      const dispatchFrame = () => {
        if (dataLines.length === 0) {
          eventName = "message";
          return;
        }
        const raw = dataLines.join("\n");
        dataLines = [];
        const name = eventName;
        eventName = "message";
        if (!ctrl.signal.aborted) this.handleFrame(name, raw);
      };

      while (!this.stopped) {
        const { done, value } = await reader.read();
        if (done || ctrl.signal.aborted) break;
        this.lastByteAt = Date.now();
        buffer += decoder.decode(value, { stream: true });
        let start = 0;
        let newlineIdx = buffer.indexOf("\n", start);
        while (newlineIdx !== -1) {
          const end = newlineIdx > start && buffer.charCodeAt(newlineIdx - 1) === 13 ? newlineIdx - 1 : newlineIdx;
          const line = buffer.slice(start, end);
          start = newlineIdx + 1;
          if (line === "") {
            dispatchFrame();
          } else if (line.startsWith(":")) {
            // heartbeat comment
          } else if (line.startsWith("event:")) {
            eventName = line.slice(6).trim();
          } else if (line.startsWith("data:")) {
            dataLines.push(line.slice(5).trimStart());
          }
          newlineIdx = buffer.indexOf("\n", start);
        }
        if (start > 0) buffer = buffer.slice(start);
      }
    } catch (err) {
      if (this.stopped || (err instanceof DOMException && err.name === "AbortError")) {
        return;
      }
    }

    if (!this.stopped && !ctrl.signal.aborted) {
      const delay = this.retryDelayMs;
      this.retryDelayMs = Math.min(this.retryDelayMs * 2, 10_000);
      this.retryTimer = window.setTimeout(() => {
        this.retryTimer = null;
        void this.connect(true);
      }, delay);
    }
  }

  private handleFrame(eventName: string, raw: string) {
    let parsed: Record<string, unknown>;
    try {
      parsed = JSON.parse(raw) as Record<string, unknown>;
    } catch {
      return;
    }

    if (eventName === "snapshot") {
      const seq = Number(parsed.sequence ?? 0);
      this.flushDeltas();
      if (seq < this.cursor) this.replayedApprovals.clear();
      this.snapshotWatermark = seq;
      this.snapshotHasWorkers = Array.isArray(parsed.workers);
      this.snapshotLive = parsed.live as SessionDetail | undefined;
      this.callbacks.onSnapshot?.({
        sequence: seq,
        workers: Array.isArray(parsed.workers) ? parsed.workers.flatMap((worker) => workerJob(worker)) : undefined,
        live: this.snapshotLive,
      });
      // Replay advances only as events are consumed. A reset may lower the cursor.
      if (seq < this.cursor) {
        this.cursor = seq;
        this.uiCommandCursor = 0;
        this.callbacks.onUiCommandCursor?.(0);
        this.callbacks.onCursor?.(seq);
      }
      return;
    }

    if (eventName === "update" || Array.isArray(parsed.events)) {
      const batch = Array.isArray(parsed.events) ? parsed.events : [];
      for (const item of batch) {
        if (this.stopped) break;
        if (item && typeof item === "object") {
          this.handleSingleEvent("event", item as Record<string, unknown>);
        }
      }
    } else {
      this.handleSingleEvent(eventName, parsed);
    }
    if (this.rafId === null) this.flushCursor();
    if (this.cursor >= this.snapshotWatermark) this.flushApprovals();
  }

  private handleSingleEvent(eventName: string, parsed: Record<string, unknown>) {
    const seq = Number(parsed.sequence ?? 0);
    if (seq > this.snapshotWatermark) this.flushApprovals();

    // The server normalizes stored messages and tool cards in event_frame.
    const kind = typeof parsed.kind === "string" ? parsed.kind : eventName;
    const inner = parsed.payload && typeof parsed.payload === "object" ? record(parsed.payload) : parsed;

    if (seq > 0 && seq <= this.cursor && kind !== "ui_command") return;
    const isDeltaEvent = kind === "stream_item" || kind === "assistant_narrative";
    if (seq > this.cursor) {
      this.cursor = seq;
      if (isDeltaEvent) {
        this.pendingCursor = seq;
      } else {
        this.pendingCursor = null;
        this.callbacks.onCursor?.(seq);
      }
    }

    const turnId = (parsed.turn_id as string) || (inner.turn_id as string) || undefined;
    const replay = seq > 0 && seq <= this.snapshotWatermark;
    const live = replay ? this.snapshotLive : undefined;
    const activeTurn = live?.active_turn?.turn_id;
    const historicalTurn = Boolean(live && turnId && turnId !== activeTurn);
    if (this.pendingTurnId !== turnId) this.flushDeltas();

    switch (kind) {
      case "stream_item": {
        if (historicalTurn) break;
        const channel = String(inner.channel || "");
        const state = String(inner.state || "");
        const text = typeof inner.text === "string" ? inner.text : "";
        if (channel === "text" && !live?.live_message) {
          if (state === "delta" && text) {
            if (turnId !== this.lastTextTurnId) {
              this.lastTextTurnId = turnId;
              this.lastTextItemId = null;
              this.hasEmittedText = false;
            }
            const itemId = typeof inner.item_id === "string" && inner.item_id ? inner.item_id : null;
            const offset = typeof inner.offset === "number" ? inner.offset : null;
            const isNewItem = this.hasEmittedText
              && ((itemId !== null && this.lastTextItemId !== null && itemId !== this.lastTextItemId)
                || (offset === 0 && !this.pendingText.endsWith("\n\n")));
            if (isNewItem && text.trim().length > 0) {
              this.pendingText = `${this.pendingText.replace(/\n+$/, "")}\n\n${text.trimStart()}`;
            } else {
              this.pendingText += text;
            }
            if (itemId !== null) this.lastTextItemId = itemId;
            this.hasEmittedText = true;
            this.pendingTurnId = turnId;
            this.scheduleFlush();
          } else if (state === "discarded") {
            this.pendingText = "";
            this.lastTextItemId = null;
            this.hasEmittedText = false;
            this.callbacks.onDiscardText?.(turnId);
          }
        } else if (channel === "reasoning") {
          if (state === "delta" && text) {
            if (turnId !== this.lastReasoningTurnId) {
              this.lastReasoningTurnId = turnId;
              this.lastReasoningItemId = null;
              this.hasEmittedReasoning = false;
            }
            const itemId = typeof inner.item_id === "string" && inner.item_id ? inner.item_id : null;
            const offset = typeof inner.offset === "number" ? inner.offset : null;
            const isNewItem = this.hasEmittedReasoning
              && ((itemId !== null && this.lastReasoningItemId !== null && itemId !== this.lastReasoningItemId)
                || (offset === 0 && !this.pendingThinking.endsWith("\n\n")));
            this.pendingThinking = isNewItem && text.trim().length > 0
              ? `${this.pendingThinking.replace(/\n+$/, "")}\n\n${text.trimStart()}`
              : this.pendingThinking + text;
            if (itemId !== null) this.lastReasoningItemId = itemId;
            this.hasEmittedReasoning = true;
            this.pendingTurnId = turnId;
            this.scheduleFlush();
          } else if (state === "completed") {
            this.pendingThinking = "";
            const full = text || (typeof inner.summary === "string" ? inner.summary : "");
            if (full) {
              this.hasEmittedReasoning = true;
              this.callbacks.onSetThinking?.(full, turnId);
            }
          } else if (state === "discarded") {
            this.pendingThinking = "";
            this.lastReasoningItemId = null;
            this.hasEmittedReasoning = false;
            this.callbacks.onSetThinking?.("", turnId);
          }
        }
        break;
      }
      case "assistant_narrative": {
        if (historicalTurn || live?.live_message) break;
        const text = typeof inner.text === "string" ? inner.text.trim() : "";
        if (text) {
          if (this.pendingText.trim().length > 0 && !this.pendingText.endsWith("\n\n")) {
            this.pendingText = `${this.pendingText.replace(/\n+$/, "")}\n\n${text}`;
          } else {
            this.pendingText += text;
          }
          this.pendingTurnId = turnId;
          this.scheduleFlush();
        }
        break;
      }
      case "assistant_progress":
      case "status": {
        if (historicalTurn) break;
        const note = kind === "assistant_progress" && typeof inner.text === "string" ? inner.text.trim() : "";
        const isModelNote = Boolean(note) && inner.origin !== "local" && typeof inner.acknowledgment_id !== "string";
        if (isModelNote) {
          this.resetTextBoundary();
          this.callbacks.onProgressNote?.(note, typeof inner.step === "number" ? inner.step : undefined, turnId);
        }
        const base = [parsed.label, inner.label, isModelNote ? null : inner.text, inner.message]
          .find((value): value is string => typeof value === "string" && value.trim().length > 0) ?? null;
        const detail = typeof inner.detail === "string" && inner.detail ? inner.detail : null;
        this.callbacks.onActivity?.(formatActivityLabel(base, detail), turnId);
        break;
      }
      case "tool_card": {
        if (historicalTurn) break;
        this.resetTextBoundary();
        const card = parsed.tool_card ? record(parsed.tool_card) : inner;
        if (typeof card.id === "string") this.callbacks.onToolCard?.(card as unknown as ToolCall, turnId);
        break;
      }
      case "task_plan_updated": {
        if (!live && Array.isArray(inner.steps)) this.callbacks.onTaskPlan?.({ ...inner, turn_id: turnId } as unknown as TaskPlan);
        break;
      }
      case "approval_required": {
        this.flushDeltas();
        if (typeof inner.approval_id === "string") {
          const approval = { ...inner, turn_id: turnId } as unknown as ApprovalRequest;
          if (!live) this.callbacks.onApproval?.(approval);
          else if (activeTurn && !historicalTurn && live.pending_approval) this.replayedApprovals.set(approval.approval_id, approval);
        }
        break;
      }
      case "approval_resolved": {
        if (typeof inner.approval_id === "string") {
          const summary = asAnsweredQuestionGroup(inner.summary);
          if (live) this.replayedApprovals.set(inner.approval_id, null);
          else if (summary) this.callbacks.onApprovalResolved?.(inner.approval_id, summary, turnId);
          else this.callbacks.onApprovalResolved?.(inner.approval_id);
        }
        break;
      }
      case "browser_manual_handoff":
        if (!historicalTurn) this.callbacks.onBrowserHandoff?.({ state: "waiting" });
        break;
      case "computer_manual_handoff":
        if (!historicalTurn) {
          this.callbacks.onComputerHandoff?.({
            ...inner,
            state: typeof inner.state === "string" && inner.state ? inner.state : "waiting",
            ...(turnId ? { turn_id: turnId } : {}),
          });
        }
        break;
      case "worker":
      case "worker_activity": {
        if (Array.isArray(inner.workers)) {
          if (!(replay && this.snapshotHasWorkers)) this.callbacks.onWorkers?.(inner.workers.flatMap((worker) => workerJob(worker)), false, replay);
        } else if (inner.activity || !(replay && this.snapshotHasWorkers)) {
          const delta = workerJob(inner.job ?? inner, inner.job_id, inner.activity, inner.source_session_id);
          if (delta.length) this.callbacks.onWorkers?.(delta, true, replay);
        }
        break;
      }
      case "canvas_card":
        if (seq > this.uiCommandCursor && !historicalTurn && !(replay && turnId && this.renderedTurns.has(turnId))) {
          if (replay) this.callbacks.onArtifactChanged?.(inner, turnId, true);
          else this.callbacks.onArtifactChanged?.(inner, turnId);
        }
        break;
      case "inline_widget": {
        const widgetTurn = (typeof inner.turn_id === "string" && inner.turn_id) || turnId;
        if (widgetTurn) this.callbacks.onInlineWidget?.(widgetTurn, inner);
        break;
      }
      case "ui_command": {
        if (seq <= this.uiCommandCursor || typeof inner.action !== "string") break;
        if (!(replay && turnId && this.renderedTurns.has(turnId))) {
          // Replayed toasts still carry layout changes, but never notify again.
          const cmd = (replay && inner.action === "toast" ? { ...inner, message: undefined } : inner) as unknown as UiCommand;
          if (replay) this.callbacks.onUiCommand?.(cmd, turnId, true);
          else this.callbacks.onUiCommand?.(cmd, turnId);
        }
        this.uiCommandCursor = seq;
        this.callbacks.onUiCommandCursor?.(seq);
        break;
      }
      case "user_inject": {
        const text = typeof inner.message === "string" ? inner.message : "";
        const msgId = typeof inner.message_id === "string" ? inner.message_id : undefined;
        const atts = Array.isArray(inner.attachments) ? inner.attachments.filter((p): p is string => typeof p === "string" && p.length > 0) : undefined;
        if (text || atts?.length) this.callbacks.onUserInject?.(text, msgId, turnId, atts?.length ? atts : undefined);
        break;
      }
      case "request_budget":
        return this.callbacks.onBudget?.(inner, turnId, seq);
      case "disk_low":
      case "component_degraded": {
        const key = `${turnId}:${kind}`;
        if (!replay && !this.warnings.has(key)) {
          this.warnings.add(key);
          this.callbacks.onWarning?.(kind, inner, turnId);
        }
        break;
      }
      case "session_close_finished":
        return this.callbacks.onSessionCloseFinished?.();
      case "error":
      case "done":
        this.resetTextBoundary();
        return this.callbacks.onDone?.(kind === "error" ? { ...inner, status: inner.status ?? "error" } : inner, turnId);
    }
  }
}
