import { create } from "zustand";
import { api, ApiError, makeClientRequestId } from "../lib/api";
import {
  clearComposerRecovery, consumeLogoutCookie, flushComposerDraftPersistence, hasNewLogoutBroadcast,
  isComposerAttemptPersisted, LOGOUT_BROADCAST_KEY, persistComposerDrafts, restoreComposerDrafts,
  schedulePersistComposerDrafts, type StoredAttempt,
} from "../lib/composerDraftStorage";
import { globalEventBus } from "../lib/eventBus";
import { SessionStream } from "../lib/sessionStream";
import type {
  AgentPersona, AgentSurface, AnsweredQuestionGroup, ApprovalRequest, Attachment, ChatMessage, GlobalEventEnvelope,
  InspectorMode, InspectorTab, LiveMode, MetaInfo, ModelsCatalog, NotificationItem, PermissionsState,
  SecondaryView, SessionDetail, SessionPreview, SessionRun, SessionSummary, SlashCatalog, StageTabId,
  TaskPlan, ThemeMode, ToastItem, ToolCall, TurnMeter, TurnTrace, UiCommand, WorkerJob, WorkInboxSnapshot, WorkTimelineEntry,
} from "../lib/types";

const isLiveStage = (tab?: StageTabId | AgentSurface | null): tab is LiveMode =>
  tab === "browser" || tab === "computer" || tab === "docker";
const addStage = (tabs: StageTabId[], stage?: StageTabId | null): StageTabId[] =>
  stage && !tabs.includes(stage) ? [...tabs, stage] : tabs;
const collapseSidebar = (maxWidth = 1100): boolean =>
  typeof window !== "undefined" && window.innerWidth < maxWidth;
const sidebarPatch = (sidebar?: string): Partial<AppState> =>
  sidebar === "open" ? { sidebarOpen: true } : sidebar === "collapse" ? { sidebarOpen: false } : {};

function parsePanelSize(size?: string): { inspectorMode?: InspectorMode; inspectorWidth?: number } {
  const inspectorMode: InspectorMode | undefined =
    size === "fullscreen" ? "fullscreen" : size === "wide" ? "wide" : size === "default" || size === "compact" ? "default" : undefined;
  return { inspectorMode, inspectorWidth: size === "compact" ? 380 : size === "default" ? 440 : undefined };
}

const RESET_SESSION_UI = {
  stageTabs: [] as StageTabId[],
  agentActiveSurface: null as AgentSurface | null,
  agentSurfaceLabel: null as string | null,
  selectedFilePath: null as string | null,
  selectedFileLine: null as number | null,
  selectedCanvasCardId: null as string | null,
  changedCanvasCardIds: [] as string[],
};

const surfaceFocus = new Map<string, string | null>();
function lockSurface(s: AppState, turnId = s.activeSessionId ? s.runsById[s.activeSessionId]?.turnId ?? null : null) {
  if (s.activeSessionId) surfaceFocus.set(s.activeSessionId, turnId);
}

function routeSurface(s: AppState, stage: StageTabId, source: "manual" | "agent" | "inferred" = "manual", turnId?: string, extra: Partial<AppState> = {}): Partial<AppState> {
  const sid = s.activeSessionId;
  const turn = turnId ?? (sid ? s.runsById[sid]?.turnId : null) ?? null;
  if (source === "inferred" && sid && surfaceFocus.has(sid) && (surfaceFocus.get(sid) === turn || !s.inspectorOpen)) return {};
  if (source !== "inferred") lockSurface(s, turn);
  const live = isLiveStage(stage);
  return {
    inspectorOpen: true,
    sidebarOpen: source !== "manual" && !s.inspectorOpen && collapseSidebar() ? false : s.sidebarOpen,
    inspectorTab: live ? "live" : stage,
    liveMode: live ? stage : s.liveMode,
    stageTabs: addStage(s.stageTabs, stage),
    ...(source !== "manual" ? { agentActiveSurface: stage } : {}),
    ...extra,
  };
}

function canvasPatch(s: AppState, payload: Record<string, unknown>, turnId?: string): Partial<AppState> {
  const changed = Array.isArray(payload?.changed) ? payload.changed.filter((id): id is string => typeof id === "string") : [];
  const focus = typeof payload?.focus === "string" ? payload.focus : null;
  const panel = payload?.panel as { open?: boolean; size?: string } | undefined;
  const { inspectorMode, inspectorWidth } = parsePanelSize(panel?.size);
  return {
    ...(payload.op !== "clear" || panel?.open === true ? routeSurface(s, "canvas", "inferred", turnId, {
      ...(panel?.open === false ? { inspectorOpen: false } : {}),
      ...(inspectorMode ? { inspectorMode } : {}), ...(inspectorWidth ? { inspectorWidth } : {}),
    }) : {}),
    selectedCanvasCardId: focus,
    ...(focus ? { canvasFocusNonce: s.canvasFocusNonce + 1 } : {}),
    changedCanvasCardIds: changed,
  };
}

const PANEL_KEY = "kageha.panel.v1:";
const PANEL_FIELDS = ["stageTabs", "inspectorOpen", "inspectorTab", "liveMode", "inspectorWidth", "inspectorMode", "selectedFilePath", "selectedFileLine", "selectedCanvasCardId", "agentActiveSurface"] as const;
type PanelNavigation = Pick<AppState, typeof PANEL_FIELDS[number]> & { preview: SessionPreview | null; uiCommandSeq: number; focusTurnId: string | null };
const panelNavigation = (s: AppState, sid: string): PanelNavigation => ({
  ...Object.fromEntries(PANEL_FIELDS.map((key) => [key, s[key]])) as Pick<AppState, typeof PANEL_FIELDS[number]>,
  preview: s.previewBySession[sid] ?? null, uiCommandSeq: s.uiCommandSeqBySession[sid] ?? 0,
  focusTurnId: surfaceFocus.get(sid) ?? s.runsById[sid]?.turnId ?? null,
});
function restorePanel(sid: string): Partial<AppState> {
  surfaceFocus.delete(sid);
  try {
    const saved = JSON.parse(localStorage.getItem(PANEL_KEY + sid) ?? "null") as PanelNavigation | null;
    const stages = ["preview", "browser", "computer", "docker", "files", "canvas", "subagents"];
    if (!saved || !Array.isArray(saved.stageTabs) || !saved.stageTabs.every((tab) => stages.includes(tab)) ||
        !["preview", "live", "files", "canvas", "subagents"].includes(saved.inspectorTab) ||
        !["browser", "computer", "docker"].includes(saved.liveMode)) return { inspectorOpen: false };
    surfaceFocus.set(sid, saved.focusTurnId ?? null);
    return {
      ...Object.fromEntries(PANEL_FIELDS.map((key) => [key, saved[key]])),
      previewBySession: { ...useAppStore.getState().previewBySession, [sid]: saved.preview ?? null },
      uiCommandSeqBySession: { ...useAppStore.getState().uiCommandSeqBySession, [sid]: saved.uiCommandSeq || 0 },
    };
  } catch { return { inspectorOpen: false }; }
}

function meterFromBudget(payload: Record<string, unknown>, turnId?: string): TurnMeter {
  const number = (key: string) => typeof payload[key] === "number" && Number.isFinite(payload[key]) ? Math.max(0, payload[key] as number) : undefined;
  return {
    turnId, modelCalls: number("used_model_calls") ?? 0, maxModelCalls: number("max_model_calls"),
    inputTokens: number("reported_input_tokens") ?? 0, outputTokens: number("reported_output_tokens") ?? 0,
    cachedTokens: number("cached_tokens") ?? 0, contextTokens: number("last_call_input_tokens"),
    costUsd: number("cost_usd"), activeMs: number("active_duration_ms"), updatedAt: Date.now(),
  };
}
const meterSequences = new Map<string, number>();

function indexSessions(list: SessionSummary[] = []) {
  return { sessionsById: Object.fromEntries(list.map((session) => [session.session_id, session])), sessionOrder: list.map((session) => session.session_id) };
}

function appendTimelineNote(timeline: WorkTimelineEntry[], rawText: string, step?: number): WorkTimelineEntry[] {
  const text = rawText.trim();
  if (!text) return timeline;
  const normalized = text.replace(/\s+/g, " ");
  const last = timeline[timeline.length - 1];
  if (last?.kind === "note" && last.text.replace(/\s+/g, " ") === normalized) {
    return timeline;
  }
  return [...timeline, { kind: "note", id: `note-${timeline.length}-${step ?? "live"}`, text, step }];
}

const mergeTrace = (next: TurnTrace, prev?: TurnTrace): TurnTrace => ({
  tools: next.tools.length > 0 ? next.tools : (prev?.tools ?? []),
  reasoning: next.reasoning || prev?.reasoning || "",
  timeline: next.timeline?.length ? next.timeline : prev?.timeline,
  durationSec: next.durationSec ?? prev?.durationSec,
  taskPlan: next.taskPlan ?? prev?.taskPlan,
});

const isMainAssistantTurnMsg = (m: ChatMessage, turnId: string) =>
  m.role === "assistant" && m.turn_id === turnId && m.job_reply_id === undefined;

const patchSession = (s: AppState, sid: string, patch: Partial<Omit<SessionSummary, "task_plan">>, includeDetail = false): Partial<AppState> => ({
  ...(s.sessionsById[sid] ? { sessionsById: { ...s.sessionsById, [sid]: { ...s.sessionsById[sid], ...patch } } } : {}),
  ...(includeDetail && s.detailsById[sid] ? { detailsById: { ...s.detailsById, [sid]: { ...s.detailsById[sid], ...patch } } } : {}),
});

const toastError = (
  get: () => AppState,
  title: string,
  err: unknown,
  opts?: { tone?: ToastItem["tone"]; sessionId?: string; fallback?: string },
) => {
  if (err instanceof Error && err.name === "AbortError") return;
  get().pushToast({
    title,
    body: err instanceof Error ? err.message : (opts?.fallback ?? "Unknown error"),
    tone: opts?.tone ?? "error",
    sessionId: opts?.sessionId,
  });
};

async function runAction<T>(get: () => AppState, title: string | null, action: () => Promise<T>,
  opts?: Parameters<typeof toastError>[3]): Promise<T | null> {
  try { return await action(); }
  catch (err) { if (title) toastError(get, title, err, opts); return null; }
}

function withoutEntry<T>(items: Record<string, T>, key: string): Record<string, T> {
  const next = { ...items };
  delete next[key];
  return next;
}

const storeDetail = (s: AppState, sid: string, detail: SessionDetail): Partial<AppState> => ({
  detailsById: { ...s.detailsById, [sid]: detail },
  sessionsById: { ...s.sessionsById, [sid]: { ...s.sessionsById[sid], ...detail } },
});

function updateDetail(s: AppState, sid: string, update: (detail: SessionDetail) => SessionDetail): Partial<AppState> {
  const detail = s.detailsById[sid];
  if (!detail) return {};
  const next = update(detail);
  return next === detail ? {} : { detailsById: { ...s.detailsById, [sid]: next } };
}

function resolveLiveModeFromSurface(surface?: string | null, selectedTarget?: string | null): LiveMode | null {
  const s = (surface || "").toLowerCase();
  const t = (selectedTarget || "").toLowerCase();
  if (s.includes("browser")) return "browser";
  if (s.includes("docker") || s.includes("linux") || s.includes("machine") || s === "ssh_desktop" || (s === "computer" && (t === "machine" || t === "remote"))) {
    return "docker";
  }
  if (s.includes("computer") || s.includes("desktop") || s === "local_mac") return "computer";
  return t === "machine" ? "docker" : null;
}

const FILE_WRITE_TOOLS = new Set(["write_file", "edit_file", "create_file", "patch_file", "save_artifact", "file_write"]);

function classifyToolForRightPanel(card: ToolCall, currentLiveMode: LiveMode): { surface?: AgentSurface; bumpLive?: boolean; bumpArtifacts?: boolean } {
  const name = (card.name || "").toLowerCase();
  const preview = (card.args_preview || "").toLowerCase();
  const live = (surface: LiveMode) => ({ surface, bumpLive: true });
  if (name === "browser" || name.startsWith("browser_") || name.startsWith("web_browser") || name.startsWith("playwright")) return live("browser");
  if (name === "machine" || name.startsWith("machine_") || name.startsWith("docker") || name.startsWith("linux_desktop") || name.startsWith("linux_computer")) return live("docker");
  if (name === "computer" || name.startsWith("computer_") || name.startsWith("desktop_") || name.startsWith("gui_")) {
    return live(currentLiveMode === "docker" || /docker_desktop|linux_host|ssh_desktop|linux/.test(preview) ? "docker" : "computer");
  }
  if (FILE_WRITE_TOOLS.has(name)) return { bumpArtifacts: true };
  if (name.includes("spawn_agent") || name.includes("agent_spawn") || name.includes("subagent") || name.startsWith("delegate") || name.startsWith("worker")) return { surface: "subagents" };
  return {};
}

function buildTracesFromEvents(events: Array<Record<string, unknown>>): Record<string, TurnTrace> {
  const byTurn: Record<string, { toolsById: Record<string, ToolCall>; toolOrder: string[]; timeline: WorkTimelineEntry[]; reasoning: string; minStart?: number; maxEnd?: number; taskPlan?: TaskPlan }> = {};
  const ensure = (turnId: string) => (byTurn[turnId] ??= { toolsById: {}, toolOrder: [], timeline: [], reasoning: "" });

  for (const ev of events) {
    const turnId = typeof ev.turn_id === "string" ? ev.turn_id : "";
    if (!turnId) continue;
    const kind = typeof ev.kind === "string" ? ev.kind : typeof ev.event === "string" ? ev.event : "";
    if (kind === "tool_card") {
      const card = (ev.tool_card && typeof ev.tool_card === "object" ? ev.tool_card : ev.payload && typeof ev.payload === "object" ? ev.payload : null) as ToolCall | null;
      if (!card || typeof card.id !== "string") continue;
      const b = ensure(turnId);
      if (!b.toolsById[card.id]) {
        b.toolOrder.push(card.id);
        b.timeline.push({ kind: "tool", id: card.id });
      }
      b.toolsById[card.id] = { ...b.toolsById[card.id], ...card };
      if (typeof card.started_at === "number") b.minStart = b.minStart === undefined ? card.started_at : Math.min(b.minStart, card.started_at);
      const endTs = card.finished_at ?? card.started_at;
      if (typeof endTs === "number") b.maxEnd = b.maxEnd === undefined ? endTs : Math.max(b.maxEnd, endTs);
    } else if (kind === "assistant_progress" && ev.payload && typeof ev.payload === "object") {
      const payload = ev.payload as Record<string, unknown>;
      const text = typeof payload.text === "string" ? payload.text.trim() : "";
      if (text && payload.origin !== "local" && typeof payload.acknowledgment_id !== "string") {
        const b = ensure(turnId);
        const step = typeof payload.step === "number" ? payload.step : undefined;
        b.timeline = appendTimelineNote(b.timeline, text, step);
      }
    } else if (kind === "task_plan_updated" && ev.payload && typeof ev.payload === "object") {
      const plan = ev.payload as TaskPlan;
      if (Array.isArray(plan.steps)) ensure(turnId).taskPlan = { ...plan, turn_id: turnId };
    } else if (kind === "stream_item") {
      const payload = (ev.payload as Record<string, unknown>) || {};
      if (payload.channel === "reasoning") {
        const b = ensure(turnId);
        const text = typeof payload.text === "string" ? payload.text : "";
        if (payload.state === "delta" && text) b.reasoning += text;
        else if (payload.state === "completed") b.reasoning = text || (typeof payload.summary === "string" ? payload.summary : b.reasoning);
        else if (payload.state === "discarded") b.reasoning = "";
      }
    }
  }

  const out: Record<string, TurnTrace> = {};
  for (const [turnId, b] of Object.entries(byTurn)) {
    const tools = b.toolOrder.map((id) => b.toolsById[id]).filter(Boolean);
    const durationSec = b.minStart !== undefined && b.maxEnd !== undefined && b.maxEnd > b.minStart ? b.maxEnd - b.minStart : undefined;
    if (tools.length > 0 || b.reasoning.trim() || b.timeline.length > 0 || b.taskPlan) {
      out[turnId] = { tools, reasoning: b.reasoning, ...(b.timeline.length > 0 ? { timeline: b.timeline } : {}), durationSec, taskPlan: b.taskPlan };
    }
  }
  return out;
}

const emptyRun = (sessionId: string): SessionRun => ({
  sessionId, status: "idle", turnId: null, cursor: 0, liveText: "", liveThinking: "",
  activityLabel: null, tools: {}, toolOrder: [], timeline: [], workers: [], taskPlan: null,
  answeredQuestions: [], pendingApproval: null, browserHandoff: null, computerHandoff: null, error: null,
});

function upsertAnsweredQuestion(
  existing: AnsweredQuestionGroup[] | undefined,
  group: AnsweredQuestionGroup,
): AnsweredQuestionGroup[] {
  const list = existing ?? [];
  const idx = list.findIndex((item) => item.id === group.id);
  return idx >= 0 ? list.map((item, i) => (i === idx ? group : item)) : [...list, group];
}

function recordAnsweredInDetail(
  s: AppState,
  sessionId: string,
  turnId: string | undefined,
  summary: AnsweredQuestionGroup | null | undefined,
): Partial<AppState> {
  if (!summary || !turnId) return {};
  return updateDetail(s, sessionId, (detail) => ({
    ...detail,
    answered_questions: { ...(detail.answered_questions ?? {}), [turnId]: upsertAnsweredQuestion(detail.answered_questions?.[turnId], summary) },
    messages: detail.messages.map((m) =>
      isMainAssistantTurnMsg(m, turnId) ? { ...m, answered_questions: upsertAnsweredQuestion(m.answered_questions, summary) } : m,
    ),
  }));
}

const approvalsFor = (run: SessionRun) => run.pendingApprovals ?? (run.pendingApproval ? [run.pendingApproval] : []);

function withApprovals(run: SessionRun, approvals: ApprovalRequest[]): SessionRun {
  const blocking = approvals.find((a) => a.nonblocking !== true);
  return {
    ...run,
    pendingApprovals: approvals,
    pendingApproval: blocking ?? approvals[0] ?? null,
    status: blocking ? "waiting_approval" : run.status === "waiting_approval" ? (run.turnId ? "streaming" : "idle") : run.status,
  };
}

function runFromDetail(run: SessionRun, detail: SessionDetail) {
  const turnId = detail.active_turn?.turn_id ?? null;
  const sameTurn = turnId === run.turnId;
  const approval = detail.pending_approval;
  const approvals = approvalsFor(run).filter((item) => item.approval_id !== approval?.approval_id);
  if (approval) approvals.push(approval);
  return withApprovals({
    ...run,
    turnId,
    status: detail.active || turnId ? "streaming" : "idle",
    startedAt: turnId ? (sameTurn && run.startedAt ? run.startedAt : Date.now()) : undefined,
    activityLabel: turnId && sameTurn ? run.activityLabel : null,
    liveText: turnId ? detail.live_message || (sameTurn ? run.liveText : "") : "",
    liveThinking: turnId && sameTurn ? run.liveThinking : "",
    tools: turnId && sameTurn ? run.tools : {},
    toolOrder: turnId && sameTurn ? run.toolOrder : [],
    timeline: turnId && sameTurn ? (run.timeline ?? []) : [],
    browserHandoff: turnId && !sameTurn
      ? (run.browserHandoff?.turn_id === turnId ? run.browserHandoff : null)
      : (run.browserHandoff ?? null),
    computerHandoff: turnId && !sameTurn ? null : (run.computerHandoff ?? null),
    taskPlan: detail.task_plan ?? run.taskPlan,
    inlineWidgets: turnId ? (detail.inline_widgets?.[turnId] ?? (sameTurn ? run.inlineWidgets : null)) : null,
    answeredQuestions: turnId ? (detail.answered_questions?.[turnId] ?? (sameTurn ? (run.answeredQuestions ?? []) : [])) : [],
    error: null, failure_code: null, failure_detail: null,
  }, approvals);
}

const addApproval = (run: SessionRun, approval: ApprovalRequest) =>
  withApprovals(run, [...approvalsFor(run).filter((item) => item.approval_id !== approval.approval_id), approval]);

const resolveApproval = (run: SessionRun, id: string) =>
  withApprovals(
    { ...run, workers: run.workers.map((w) => (w.pending_approval?.approval_id === id ? { ...w, pending_approval: null } : w)) },
    approvalsFor(run).filter((a) => a.approval_id !== id),
  );

function beginTurnPatch(r: SessionRun, turnId?: string) {
  const isNewTurn = Boolean(turnId && turnId !== r.turnId);
  return { turnId: turnId ?? r.turnId, startedAt: isNewTurn ? Date.now() : (r.startedAt ?? Date.now()), isNewTurn };
}

function mergeWorkers(current: WorkerJob[], incoming: Array<WorkerJob & { job_id?: string }>, opts?: { cardId?: string; authoritative?: boolean }): WorkerJob[] {
  const merged = new Map(current.map((w) => [w.id, w]));
  for (const raw of incoming) {
    const id = opts?.authoritative ? raw.id : (raw.job_id || raw.id);
    if (!id) continue;
    const prev = merged.get(id);
    if (opts?.authoritative) {
      if (raw.revision !== undefined && (prev?.revision ?? -1) > raw.revision) continue;
      if (raw.revision !== undefined && raw.objective) {
        for (const [k, item] of merged) {
          if (k !== id && item.revision === undefined && (item.objective || item.task) === raw.objective) merged.delete(k);
        }
      }
      merged.set(id, { ...prev, ...raw });
    } else {
      if (raw.job_id && opts?.cardId && merged.get(opts.cardId)?.revision === undefined) merged.delete(opts.cardId);
      if (!prev || prev.revision === undefined) {
        merged.set(id, {
          ...prev, ...raw, id,
          title: raw.title || raw.name || prev?.title,
          objective: raw.objective || raw.task || prev?.objective,
          status: raw.status || raw.state || prev?.status || "queued",
        });
      }
    }
  }
  return [...merged.values()];
}

function initialTheme(): ThemeMode {
  const attr = typeof document !== "undefined" ? document.documentElement.getAttribute("data-theme") : null;
  return attr === "light" || attr === "dark" ? attr : "dark";
}

const clampSidebarWidth = (width: number) => Math.max(220, Math.min(380, Math.round(width)));

function initialSidebarWidth(): number {
  try {
    const width = Number(localStorage.getItem("kageha.sidebarWidth") ?? 260);
    if (Number.isFinite(width)) return clampSidebarWidth(width);
  } catch { /* ignore */ }
  return 260;
}

function initialSidebarOpen(): boolean {
  if (typeof window === "undefined") return true;
  if (window.innerWidth < 900) return false;
  try {
    const raw = localStorage.getItem("kageha.sidebarOpen");
    if (raw === "true") return true;
    if (raw === "false") return false;
  } catch { /* ignore */ }
  return true;
}

function sessionIdFromLocation(): string | null {
  if (typeof window === "undefined") return null;
  const match = window.location.pathname.match(/^\/t\/([a-zA-Z0-9_-]+)/);
  return match ? match[1] : new URLSearchParams(window.location.search).get("session");
}

// Active single-session SSE handle & concurrency/race guards
let activeStream: SessionStream | null = null;
let activeStreamSessionId: string | null = null;
let sessionGeneration = 0;
let authGeneration = 0;
let creatingSession: Promise<string | null> | null = null;
let creatingSessionGeneration = -1;
let creatingSessionAuthGen = -1;
let carryPendingDraft = false;
let draftOwnerSeq = 0;
const nextDraftOwner = () => `draft-${++draftOwnerSeq}`;
const modelSaves = new Map<string, Promise<void>>();
const previewRequests = new Map<string, symbol>();
const admissions = new Set<string>();
const openingSessions = new Map<string, number>();
let busUnsubscribe: (() => void) | null = null;
let refreshTimer: number | null = null;
let resyncing = false;
let bootRequest = 0;
let bootInFlight: Promise<void> | null = null;
let runtimeController: AbortController | null = null;
let runtimeGeneration = 0;
const pendingReads = new Map<string, Promise<unknown>>();
const envSyncEpochs = new Map<string, number>();
const bumpEnvSyncEpoch = (sid: string) => {
  const next = (envSyncEpochs.get(sid) ?? 0) + 1;
  envSyncEpochs.set(sid, next);
  return next;
};
const recentDetails = new Map<string, { detail: SessionDetail; fetchedAt: number }>();
const traceRequests = new Map<string, symbol>();
const traceCursors = new Map<string, number>();

export const getAuthGeneration = () => authGeneration;

function looksLikeVerificationCode(rawMessage: string): boolean {
  let msg = rawMessage;
  const trimmedStart = msg.replace(/^\p{White_Space}+/u, "");
  const firstToken = trimmedStart.split(/\p{White_Space}+/u, 1)[0];
  if (firstToken && firstToken.toLowerCase() === "/machine") {
    msg = trimmedStart.slice("/machine".length).replace(/^\p{White_Space}+/u, "");
  }
  const line = msg.split(/\r?\n/).map((l) => l.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "")).find((l) => l.length > 0);
  if (!line) return false;
  const lower = line.toLowerCase();
  const prefix = ["the code is", "verification code:", "verification code", "code is", "code:", "code"]
    .find((p) => lower.startsWith(p));
  const rest = (prefix ? line.slice(prefix.length) : line)
    .replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "")
    .replace(/\.+$/, "");
  const grouped = rest.includes(" ") || rest.includes("-");
  const compact = rest.replace(/[ -]/g, "");
  return compact.length >= 4 && compact.length <= 12 && /[0-9]/.test(compact)
    && (grouped ? /^[0-9]+$/.test(compact) : /^[a-zA-Z0-9]+$/.test(compact));
}

// Share reads only while pending; server events and explicit refreshes remain fresh.
function sharedRead<T>(key: string, read: () => Promise<T>): Promise<T> {
  const pending = pendingReads.get(key);
  if (pending) return pending as Promise<T>;
  const request = read().finally(() => {
    if (pendingReads.get(key) === request) pendingReads.delete(key);
  });
  pendingReads.set(key, request);
  return request;
}

const readSession = (sessionId: string) =>
  sharedRead(`detail:${sessionId}`, () => api.getSession(sessionId));

let appConsumers = 0;
export function retainAppRuntime() {
  appConsumers += 1;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    appConsumers -= 1;
    // React StrictMode immediately mounts again after its cleanup probe.
    queueMicrotask(() => {
      if (appConsumers) return;
      sessionGeneration += 1;
      runtimeGeneration += 1;
      bootRequest += 1;
      bootInFlight = null;
      runtimeController?.abort();
      runtimeController = null;
      detachSessionStream();
      busUnsubscribe?.();
      busUnsubscribe = null;
      globalEventBus.stop();
      if (refreshTimer !== null) window.clearTimeout(refreshTimer);
      refreshTimer = null;
      pendingReads.clear();
      envSyncEpochs.clear();
      recentDetails.clear();
      traceRequests.clear();
      traceCursors.clear();
      previewRequests.clear();
      openingSessions.clear();
      resyncing = false;
    });
  };
}

function detachSessionStream() {
  const stream = activeStream;
  activeStream = null;
  activeStreamSessionId = null;
  stream?.stop();
}

export type ComposerAttempt = StoredAttempt;

export interface ComposerDraft {
  owner: string;
  revision: number;
  text: string;
  attachments: Attachment[];
  uploads: number;
  submitting: boolean;
  operation?: string;
  requestId?: string;
  attempt?: ComposerAttempt;
  sendError?: string;
  attachmentsOmitted?: boolean;
  textOmitted?: boolean;
  deleting?: boolean;
  recoveryExpiresAt?: number;
}

export const EMPTY_COMPOSER_DRAFT: ComposerDraft = {
  owner: "",
  revision: 0,
  text: "",
  attachments: [],
  uploads: 0,
  submitting: false,
};

function makeEmptyDraft(): ComposerDraft {
  return { ...EMPTY_COMPOSER_DRAFT, owner: nextDraftOwner(), attachments: [] };
}

function restoredComposerDrafts(): Record<string, ComposerDraft> {
  if (typeof window === "undefined") return {};
  if (consumeLogoutCookie()) return {};
  const saved = restoreComposerDrafts();
  const out: Record<string, ComposerDraft> = {};
  for (const [key, entry] of Object.entries(saved)) {
    out[key] = {
      owner: nextDraftOwner(),
      revision: entry.revision ?? 0,
      text: entry.text ?? "",
      attachments: [],
      uploads: 0,
      submitting: false,
      attachmentsOmitted: Boolean(entry.attachmentsOmitted),
      textOmitted: Boolean(entry.textOmitted),
      ...(entry.attempt ? { attempt: entry.attempt, requestId: entry.attempt.id } : {}),
      recoveryExpiresAt: entry.expiresAt,
    };
  }
  return out;
}

function syncDraftPersistence(drafts: Record<string, ComposerDraft>, urgent: boolean, onFailure: () => void): void {
  if (urgent) {
    if (!persistComposerDrafts(drafts)) onFailure();
  } else {
    schedulePersistComposerDrafts(drafts, onFailure);
  }
}

export interface AppState {
  booted: boolean; bootError: string | null;
  meta: MetaInfo | null; slashCatalog: SlashCatalog; permissions: PermissionsState | null;
  models: ModelsCatalog; agents: AgentPersona[];
  sessionsById: Record<string, SessionSummary>; sessionOrder: string[];
  sessionsNextOffset: number | null; loadingMoreSessions: boolean;
  detailsById: Record<string, SessionDetail>; tracesBySession: Record<string, Record<string, TurnTrace>>;
  meterBySession: Record<string, TurnMeter>; uiCommandSeqBySession: Record<string, number>;
  previewBySession: Record<string, SessionPreview | null>; runsById: Record<string, SessionRun>;
  activeSessionId: string | null; selectedModel: string | null; selectedReasoningEffort: string | null; selectedPersonaId: string;
  composerDrafts: Record<string, ComposerDraft>;
  draftStorageAvailable: boolean;
  allowSendWithoutStorage: boolean;
  updateComposerDraft: (sessionId: string | null, update: (draft: ComposerDraft) => ComposerDraft) => void;
  unlockComposerAttempt: (sessionId: string) => void;
  enableSendWithoutStorage: () => void;
  notifications: NotificationItem[]; workInbox: WorkInboxSnapshot;
  artifactVersion: number; liveVersion: number; toasts: ToastItem[];
  theme: ThemeMode; sidebarOpen: boolean; sidebarWidth: number; inspectorOpen: boolean; inspectorTab: InspectorTab;
  liveMode: LiveMode; stageTabs: StageTabId[]; agentActiveSurface: AgentSurface | null;
  agentSurfaceLabel: string | null; inspectorWidth: number; inspectorMode: InspectorMode;
  selectedFilePath: string | null; selectedFileLine: number | null;
  selectedCanvasCardId: string | null; canvasFocusNonce: number; changedCanvasCardIds: string[];
  loadingSessionId: string | null; lightboxImage: { src: string; alt: string; downloadName?: string; svg?: string } | null;
  activeView: SecondaryView; commandPaletteOpen: boolean; searchQuery: string;

  boot: () => Promise<void>;
  refreshSessions: () => Promise<void>;
  loadMoreSessions: () => Promise<void>;
  refreshConfig: () => Promise<void>;
  loadSessionTraces: (sessionId: string) => Promise<void>;
  syncSessionEnvironment: (sessionId: string, opts?: { autoOpen?: boolean; force?: boolean }) => Promise<void>;
  openSession: (sessionId: string) => Promise<void>;
  createSession: (opts?: { personaId?: string; project?: string | null; carryComposerDraft?: boolean }) => Promise<string | null>;
  renameSession: (sessionId: string, title: string) => Promise<void>;
  togglePinSession: (sessionId: string) => Promise<void>;
  deleteSession: (sessionId: string, opts?: { closeFirst?: boolean }) => Promise<void>;
  forkSession: (sessionId: string) => Promise<string | null>;
  archiveSession: (sessionId: string, archived: boolean) => Promise<void>;
  importSession: (file: File) => Promise<string | null>;
  setSessionModel: (model: string | null) => Promise<void>;
  setSessionReasoningEffort: (effort: string | null) => Promise<void>;
  setSelectedPersona: (personaId: string) => void;
  sendMessage: (text: string, opts?: { attachments?: Attachment[]; mode?: string | null; sessionId?: string; clientRequestId?: string; textRevision?: number }) => Promise<boolean>;
  steerMessage: (text: string) => Promise<void>;
  cancelTurn: () => Promise<void>;
  decideApproval: (approvalId: string, approved: boolean, scope?: "once" | "session" | "full", reason?: string) => Promise<void>;
  answerQuestion: (
    sessionId: string, questionId: string,
    payload: { answer?: string; custom_answer?: string; custom?: boolean; answers?: Record<string, unknown>; skip?: boolean },
  ) => Promise<void>;
  loadSessionPreview: (sessionId: string) => Promise<void>;
  openPreviewInInspector: (sessionId: string, payload: { dir_path?: string; port?: number; job_id?: string; title?: string }) => Promise<SessionPreview | null>;
  closeSessionPreview: (sessionId: string, stopJob?: boolean) => Promise<void>;
  setTheme: (theme: ThemeMode) => void;
  toggleTheme: () => void;
  setSidebarOpen: (open: boolean) => void;
  setSidebarWidth: (width: number) => void;
  setInspectorOpen: (open: boolean, tab?: InspectorTab) => void;
  openStageTab: (tab: StageTabId) => void;
  closeStageTab: (tab: StageTabId) => void;
  setInspectorWidth: (width: number) => void;
  setInspectorMode: (mode: InspectorMode) => void;
  applyUiCommand: (command: UiCommand, turnId?: string) => void;
  openFileInInspector: (path: string, line?: number | null) => void;
  openLightbox: (image: { src: string; alt: string; downloadName?: string; svg?: string }) => void;
  closeLightbox: () => void;
  setActiveView: (view: SecondaryView) => void;
  setCommandPaletteOpen: (open: boolean) => void;
  setSearchQuery: (q: string) => void;
  setComposerDraft: (draft: string | null) => void;
  pushToast: (toast: Omit<ToastItem, "id">) => void;
  dismissToast: (id: string) => void;
  markNotificationRead: (id: string) => Promise<void>;
}

function attachSessionStream(
  sessionId: string,
  afterSequence: number,
  set: (fn: (s: AppState) => Partial<AppState>) => void,
  get: () => AppState,
  generation = sessionGeneration,
) {
  if (generation !== sessionGeneration || get().activeSessionId !== sessionId) return;
  if (activeStreamSessionId === sessionId && activeStream) return;
  detachSessionStream();
  activeStreamSessionId = sessionId;

  const current = () => generation === sessionGeneration && activeStream === stream && get().activeSessionId === sessionId;
  const matchesTurn = (turnId?: string) => {
    if (!current()) return false;
    const run = get().runsById[sessionId];
    if (!turnId || turnId === run?.turnId) return true;
    if (run?.turnId && (run.status === "streaming" || run.status === "waiting_approval")) return false;
    const detail = get().detailsById[sessionId];
    return !detail?.turns?.some((t) => t.turn_id === turnId && turnId !== detail.active_turn?.turn_id);
  };
  const updateRun = (updater: (run: SessionRun) => SessionRun) => {
    if (!current()) return;
    set((s) => ({ runsById: { ...s.runsById, [sessionId]: updater(s.runsById[sessionId] ?? emptyRun(sessionId)) } }));
  };

  const appendDelta = (field: "liveText" | "liveThinking", chunk: string, turnId?: string) => {
    if (!matchesTurn(turnId)) return;
    updateRun((r) => {
      const t = beginTurnPatch(r, turnId);
      const prev = t.isNewTurn ? "" : r[field];
      return withApprovals({
        ...r, status: "streaming", turnId: t.turnId, startedAt: t.startedAt,
        ...(t.isNewTurn ? { timeline: [], tools: {}, toolOrder: [], browserHandoff: null, computerHandoff: null } : {}),
        [field]: prev + chunk,
        ...(field === "liveText" ? { error: null, failure_code: null, failure_detail: null } : {}),
      }, approvalsFor(r));
    });
  };

  const stream = new SessionStream(sessionId, afterSequence, {
    onCursor: (seq) => updateRun((r) => (r.cursor === seq ? r : { ...r, cursor: seq })),
    onSnapshot: ({ workers, live }) => {
      if (!current()) return;
      set((s) => {
        const prev = s.runsById[sessionId] ?? emptyRun(sessionId);
        const next = live ? runFromDetail(prev, live) : prev;
        return {
          runsById: { ...s.runsById, [sessionId]: { ...next, workers: workers ?? prev.workers } },
          detailsById: live ? { ...s.detailsById, [sessionId]: live } : s.detailsById,
          liveVersion: s.liveVersion + 1,
        };
      });
      void get().loadSessionPreview(sessionId);
    },
    onTextDelta: (chunk, turnId) => appendDelta("liveText", chunk, turnId),
    onDiscardText: (turnId) => { if (matchesTurn(turnId)) updateRun((r) => ({ ...r, liveText: "" })); },
    onThinkingDelta: (chunk, turnId) => appendDelta("liveThinking", chunk, turnId),
    onSetThinking: (text, turnId) => { if (matchesTurn(turnId)) updateRun((r) => ({ ...r, liveThinking: text })); },
    onProgressNote: (text, step, turnId) => {
      if (!matchesTurn(turnId)) return;
      updateRun((r) => {
        const t = beginTurnPatch(r, turnId);
        const baseTimeline = t.isNewTurn ? [] : (r.timeline ?? []);
        return withApprovals({
          ...r,
          status: "streaming",
          turnId: t.turnId,
          startedAt: t.startedAt,
          ...(t.isNewTurn ? { tools: {}, toolOrder: [], browserHandoff: null, computerHandoff: null } : {}),
          liveText: "",
          timeline: appendTimelineNote(baseTimeline, text, step),
        }, approvalsFor(r));
      });
    },
    onActivity: (label, turnId) => {
      if (!matchesTurn(turnId)) return;
      updateRun((r) => ({ ...r, activityLabel: label, status: r.status === "idle" && label?.toLowerCase().startsWith("continuing") ? "streaming" : r.status }));
    },
    onToolCard: (card: ToolCall, turnId) => {
      if (!matchesTurn(turnId)) return;
      updateRun((r) => {
        const t = beginTurnPatch(r, turnId);
        const baseTools = t.isNewTurn ? {} : r.tools;
        const baseOrder = t.isNewTurn ? [] : r.toolOrder;
        const baseTimeline = t.isNewTurn ? [] : (r.timeline ?? []);
        const withArchivedNote = !t.isNewTurn && r.liveText.trim()
          ? appendTimelineNote(baseTimeline, r.liveText)
          : baseTimeline;
        const isNewCard = !baseTools[card.id];
        const nextTimeline = isNewCard
          ? [...withArchivedNote, { kind: "tool" as const, id: card.id }]
          : withArchivedNote;
        const isComputerDone = (card.name === "computer" || card.name.startsWith("computer_"))
          && card.status === "done"
          && !(card.args_preview || "").includes('"permissions"');
        return {
          ...r,
          status: r.status === "idle" ? "streaming" : r.status,
          turnId: t.turnId,
          startedAt: t.startedAt,
          liveText: t.isNewTurn || r.liveText.trim() ? "" : r.liveText,
          timeline: nextTimeline,
          browserHandoff: t.isNewTurn ? null : r.browserHandoff,
          computerHandoff: isComputerDone || t.isNewTurn ? null : r.computerHandoff,
          tools: { ...baseTools, [card.id]: { ...baseTools[card.id], ...card } },
          toolOrder: isNewCard ? [...baseOrder, card.id] : baseOrder,
          workers: card.subagent_graph?.length ? mergeWorkers(r.workers, card.subagent_graph, { cardId: card.id }) : r.workers,
        };
      });
      const d = classifyToolForRightPanel(card, get().liveMode);
      set((s) => ({
        ...(d.surface ? routeSurface(s, d.surface, "inferred", turnId) : {}),
        liveVersion: d.bumpLive ? s.liveVersion + 1 : s.liveVersion,
        artifactVersion: d.bumpArtifacts ? s.artifactVersion + 1 : s.artifactVersion,
      }));
    },
    onTaskPlan: (plan: TaskPlan) => {
      if (!matchesTurn(plan.turn_id)) return;
      updateRun((r) => (r.taskPlan && r.taskPlan.turn_id === plan.turn_id && plan.revision < r.taskPlan.revision ? r : { ...r, taskPlan: plan }));
    },
    onApproval: (approval) => updateRun((r) => addApproval(r, approval)),
    onApprovalResolved: (id, summary, turnId) => {
      if (!current()) return;
      set((s) => {
        const nextRun = resolveApproval(s.runsById[sessionId] ?? emptyRun(sessionId), id);
        const resolvedTurnId = summary?.turn_id || turnId || nextRun.turnId || undefined;
        const withSummary = summary && (!nextRun.turnId || !resolvedTurnId || nextRun.turnId === resolvedTurnId)
          ? { ...nextRun, answeredQuestions: upsertAnsweredQuestion(nextRun.answeredQuestions, summary) }
          : nextRun;
        return {
          runsById: { ...s.runsById, [sessionId]: withSummary },
          ...recordAnsweredInDetail(s, sessionId, resolvedTurnId, summary),
        };
      });
    },
    onApprovalsReplayed: (changes) => updateRun((run) => {
      for (const [id, approval] of changes) run = approval ? addApproval(run, approval) : resolveApproval(run, id);
      return run;
    }),
    onWorkers: (workers, delta, replay) => {
      if (!current()) return;
      updateRun((r) => ({ ...r, workers: delta ? mergeWorkers(r.workers, workers, { authoritative: true }) : workers }));
      const hasActiveWorker = workers.some(
        (w) => /running|working|streaming|active|started|approval|waiting/.test(`${w.status ?? w.state ?? ""}`.toLowerCase()) || Boolean(w.pending_approval),
      );
      if (hasActiveWorker && !replay) set((s) => routeSurface(s, "subagents", "inferred"));
    },
    onBrowserHandoff: (handoff) => {
      if (!current()) return;
      updateRun((r) => ({ ...r, browserHandoff: handoff }));
      set((s) => ({ ...routeSurface(s, "browser", "inferred"), liveVersion: s.liveVersion + 1 }));
      void get().syncSessionEnvironment(sessionId);
    },
    onComputerHandoff: (handoff) => {
      if (!current()) return;
      const provider = typeof handoff?.provider === "string" ? handoff.provider.toLowerCase() : "";
      const targetSurface: LiveMode = /docker|linux|ssh/.test(provider) ? "docker" : "computer";
      updateRun((r) => {
        const prev = r.computerHandoff;
        const mergedPerms = handoff && prev && prev.turn_id === handoff.turn_id && Array.isArray(prev.missing_permissions) && Array.isArray(handoff.missing_permissions)
          ? [...new Set([...prev.missing_permissions, ...handoff.missing_permissions])]
          : handoff?.missing_permissions;
        return { ...r, computerHandoff: handoff ? { ...handoff, ...(mergedPerms ? { missing_permissions: mergedPerms } : {}) } : null };
      });
      set((s) => ({ ...routeSurface(s, targetSurface, "inferred"), liveVersion: s.liveVersion + 1 }));
    },
    onArtifactChanged: (payload, turnId) => {
      if (!current()) return;
      set((s) => ({ ...canvasPatch(s, payload ?? {}, turnId), artifactVersion: s.artifactVersion + 1 }));
    },
    onInlineWidget: (widgetTurnId) => {
      if (!current()) return;
      void api.getSessionCanvas(sessionId).then(({ inline_widgets }) => {
        if (!current() || !inline_widgets) return;
        const board = inline_widgets[widgetTurnId] ?? null;
        set((s) => {
          const run = s.runsById[sessionId];
          return {
            ...(run ? { runsById: { ...s.runsById, [sessionId]: !run.turnId || run.turnId === widgetTurnId ? { ...run, inlineWidgets: board } : run } } : {}),
            ...updateDetail(s, sessionId, (detail) => ({
              ...detail, inline_widgets: { ...(detail.inline_widgets ?? {}), ...inline_widgets },
              messages: detail.messages.map((m) => isMainAssistantTurnMsg(m, widgetTurnId) ? { ...m, widgets: board } : m),
            })),
          };
        });
      }).catch(() => {});
    },
    onUiCommand: (command, turnId) => { if (current()) get().applyUiCommand(command, turnId); },
    onUiCommandCursor: (seq) => { if (current()) set((s) => ({ uiCommandSeqBySession: { ...s.uiCommandSeqBySession, [sessionId]: seq } })); },
    onBudget: (payload, turnId, seq) => {
      if (!current() || seq < (meterSequences.get(sessionId) ?? 0)) return;
      meterSequences.set(sessionId, seq);
      set((s) => ({ meterBySession: { ...s.meterBySession, [sessionId]: meterFromBudget(payload, turnId) } }));
    },
    onWarning: (kind, payload) => {
      if (current()) get().pushToast({ title: kind === "disk_low" ? "Disk space low" : "Component unavailable", body: String(payload.detail ?? payload.message ?? payload.reason ?? payload.component ?? ""), tone: "warning", sessionId });
    },
    onUserInject: (message, messageId, turnId) => {
      if (!current()) return;
      set((s) => updateDetail(s, sessionId, (detail) => {
        const msgs = detail.messages ?? [];
        const matchIdx = msgs.findIndex(
          (m) => m.role === "user" && ((messageId && (m.id === messageId || m.message_id === messageId)) || (m.steering === "pending" && m.text === message)),
        );
        const nextMessages = matchIdx >= 0
          ? msgs.map((m, i) => (i === matchIdx ? { ...m, steering: "applied" as const, ...(messageId ? { message_id: messageId } : {}) } : m))
          : [...msgs, { id: messageId ?? `inject-${Date.now()}`, message_id: messageId, turn_id: turnId, role: "user" as const, text: message, steering: "applied" as const }];
        return { ...detail, messages: nextMessages };
      }));
    },
    onSessionCloseFinished: () => {
      if (!current()) return;
      recentDetails.delete(sessionId);
      void get().refreshSessions();
      void readSession(sessionId).then((detail) => {
        if (current()) set((s) => ({ detailsById: { ...s.detailsById, [sessionId]: detail } }));
      }).catch(() => {});
    },
    onDone: (payload, turnId) => {
      if (!current() || !turnId || get().runsById[sessionId]?.turnId !== turnId) return;
      const finishing = get().runsById[sessionId];
      const liveTools = finishing ? finishing.toolOrder.map((id) => finishing.tools[id]).filter(Boolean) : [];
      const liveReasoning = finishing?.liveThinking ?? "";
      const liveTimeline = finishing?.timeline ?? [];
      const livePlan = finishing?.taskPlan?.turn_id === turnId ? finishing.taskPlan : undefined;
      const liveDurationSec = finishing?.startedAt ? Math.max(0, (Date.now() - finishing.startedAt) / 1000) : undefined;
      const payloadText = [payload?.message, payload?.answer, payload?.text].find((v): v is string => typeof v === "string" && v.length > 0) ?? "";
      const failure = {
        failure_code: typeof payload.failure_code === "string" ? payload.failure_code : null,
        failure_detail: typeof payload.failure_detail === "string" ? payload.failure_detail : null,
      };
      const payloadAttachments = Array.isArray(payload?.artifacts) ? (payload.artifacts as Attachment[]) : undefined;
      const liveText = finishing?.liveText ?? "";
      const finalText = payloadText && liveText && payloadText.trimEnd() === liveText.trimEnd() ? liveText : payloadText || liveText;
      const hasBlockingApproval = Boolean(finishing && approvalsFor(finishing).some((a) => a.nonblocking !== true));
      const resultStatus = (typeof payload?.status === "string" ? payload.status : undefined) || (hasBlockingApproval ? "waiting_input" : "completed");
      const optimisticTrace: TurnTrace | null =
        liveTools.length > 0 || liveReasoning.trim() || liveTimeline.length > 0 || livePlan
          ? { tools: liveTools, reasoning: liveReasoning, ...(liveTimeline.length > 0 ? { timeline: liveTimeline } : {}), durationSec: liveDurationSec, taskPlan: livePlan }
          : null;

      // Atomic handoff: commit finished turn + trace in the same update that clears the streaming buffer.
      set((s) => {
        const prevRun = s.runsById[sessionId] ?? emptyRun(sessionId);
        const committedWidgets = prevRun.inlineWidgets ?? undefined;
        const prevDetail = s.detailsById[sessionId];
        const committedQuestions = prevRun.answeredQuestions?.length
          ? prevRun.answeredQuestions
          : prevDetail?.answered_questions?.[turnId];
        const nextRun: SessionRun = {
          ...prevRun, ...failure, status: hasBlockingApproval ? "waiting_approval" : "idle",
          activityLabel: null, startedAt: undefined, liveText: "", liveThinking: "",
          inlineWidgets: null, answeredQuestions: [], tools: {}, toolOrder: [], timeline: [],
          ...(resultStatus === "cancelled" ? { browserHandoff: null } : {}),
        };

        let nextDetailsById = s.detailsById;
        if (prevDetail && (finalText || optimisticTrace || committedWidgets || committedQuestions?.length || failure.failure_code || failure.failure_detail || ["cancelled", "error", "failed", "interrupted"].includes(resultStatus))) {
          const persona = s.agents.find((a) => a.id === s.selectedPersonaId);
          const existingIdx = prevDetail.messages.findLastIndex((m) => isMainAssistantTurnMsg(m, turnId));
          const existingMsg = existingIdx >= 0 ? prevDetail.messages[existingIdx] : undefined;
          const mergedQuestions = committedQuestions?.length ? committedQuestions : existingMsg?.answered_questions;
          const optimisticMsg: ChatMessage = {
            ...existingMsg,
            role: "assistant",
            text: finalText || existingMsg?.text || "",
            turn_id: turnId,
            result_status: resultStatus,
            ...failure,
            speaker: existingMsg?.speaker ?? (persona ? { id: persona.id, name: persona.name, avatar: persona.avatar } : undefined),
            attachments: payloadAttachments ?? existingMsg?.attachments ?? [],
            ...(committedWidgets ?? existingMsg?.widgets ? { widgets: committedWidgets ?? existingMsg?.widgets } : {}),
            ...(mergedQuestions?.length ? { answered_questions: mergedQuestions } : {}),
          };
          const nextMessages = existingIdx >= 0
            ? prevDetail.messages.map((m, i) => (i === existingIdx ? optimisticMsg : m))
            : [...prevDetail.messages, optimisticMsg];
          nextDetailsById = {
            ...s.detailsById,
            [sessionId]: { ...prevDetail, active: false, active_turn: null, live_message: "", messages: nextMessages },
          };
        }

        const prevSessionTraces = s.tracesBySession[sessionId] ?? {};
        return {
          runsById: { ...s.runsById, [sessionId]: nextRun },
          detailsById: nextDetailsById,
          tracesBySession: optimisticTrace
            ? { ...s.tracesBySession, [sessionId]: { ...prevSessionTraces, [turnId]: mergeTrace(optimisticTrace, prevSessionTraces[turnId]) } }
            : s.tracesBySession,
          agentActiveSurface: null,
          agentSurfaceLabel: null,
          liveVersion: s.liveVersion + 1,
          artifactVersion: s.artifactVersion + 1,
        };
      });

      recentDetails.delete(sessionId);
      const cursor = get().runsById[sessionId]?.cursor;
      void readSession(sessionId).then((detail) => {
        const run = get().runsById[sessionId];
        if (!current() || run?.turnId !== turnId || run.status === "streaming") return;
        recentDetails.set(sessionId, { detail, fetchedAt: Date.now() });
        set((s) => {
          const prevOptMsg = s.detailsById[sessionId]?.messages.findLast((m) => isMainAssistantTurnMsg(m, turnId));
          let reconciledMessages = detail.messages;
          if (prevOptMsg) {
            const serverIdx = detail.messages.findLastIndex((m) => isMainAssistantTurnMsg(m, turnId));
            if (serverIdx >= 0) {
              const serverMsg = detail.messages[serverIdx];
              reconciledMessages = detail.messages.map((m, i) => i === serverIdx ? {
                ...serverMsg,
                failure_code: serverMsg.failure_code ?? prevOptMsg.failure_code,
                failure_detail: serverMsg.failure_detail ?? prevOptMsg.failure_detail,
                ...(prevOptMsg.text && serverMsg.text.trimEnd() === prevOptMsg.text.trimEnd() ? { text: prevOptMsg.text } : {}),
              } : m);
            } else if (prevOptMsg.text || prevOptMsg.failure_code || prevOptMsg.failure_detail || ["error", "failed", "cancelled", "interrupted"].includes(prevOptMsg.result_status ?? "")) {
              reconciledMessages = [...detail.messages, prevOptMsg];
            }
          }
          const reconciledDetail = reconciledMessages === detail.messages ? detail : { ...detail, messages: reconciledMessages };
          return {
            ...storeDetail(s, sessionId, reconciledDetail),
            ...(run.cursor === cursor ? { runsById: { ...s.runsById, [sessionId]: runFromDetail(run, reconciledDetail) } } : {}),
          };
        });
        void get().loadSessionTraces(sessionId);
        void get().syncSessionEnvironment(sessionId);
      }).catch(() => {});
    },
  }, get().uiCommandSeqBySession[sessionId] ?? 0, (() => {
    const detail = get().detailsById[sessionId];
    return [...(detail?.turns?.map((turn) => turn.turn_id) ?? []),
      ...(detail?.messages.filter((message) => !message.job_reply_id).map((message) => message.turn_id) ?? []),
    ].filter((id): id is string => Boolean(id) && id !== detail?.active_turn?.turn_id);
  })());

  activeStream = stream;
  stream.start(true);
}

async function openCreatedSession(
  get: () => AppState,
  create: () => Promise<{ session_id: string }>,
  successTitle: string,
  errorTitle: string,
): Promise<string | null> {
  return runAction(get, errorTitle, async () => {
    const res = await create();
    await get().refreshSessions();
    await get().openSession(res.session_id);
    get().pushToast({ title: successTitle, tone: "success" });
    return res.session_id;
  });
}

export const useAppStore = create<AppState>((set, get) => ({
  booted: false, bootError: null,
  meta: null, slashCatalog: { commands: [] }, permissions: null,
  models: { models: [], all: [], default: "" }, agents: [],
  sessionsById: {}, sessionOrder: [], sessionsNextOffset: null, loadingMoreSessions: false,
  detailsById: {}, tracesBySession: {}, meterBySession: {}, uiCommandSeqBySession: {}, previewBySession: {}, runsById: {},
  activeSessionId: null, selectedModel: null, selectedReasoningEffort: null, selectedPersonaId: "main",
  composerDrafts: restoredComposerDrafts(),
  draftStorageAvailable: true,
  allowSendWithoutStorage: false,
  notifications: [], workInbox: { attention: [], recent: [] }, artifactVersion: 0, liveVersion: 0, toasts: [],
  theme: initialTheme(), sidebarOpen: initialSidebarOpen(), sidebarWidth: initialSidebarWidth(),
  inspectorOpen: false, inspectorTab: "live", liveMode: "browser", ...RESET_SESSION_UI,
  inspectorWidth: 440, inspectorMode: "default", canvasFocusNonce: 0, loadingSessionId: null,
  lightboxImage: null, activeView: null, commandPaletteOpen: false, searchQuery: "",

  boot() {
    if (consumeLogoutCookie()) {
      set({ composerDrafts: {}, draftStorageAvailable: true });
    }
    if (bootInFlight) return bootInFlight;
    if (get().booted && !get().bootError && busUnsubscribe) return Promise.resolve();
    const pending = (async () => {
      const request = ++bootRequest;
      const generation = sessionGeneration;
      const authGen = authGeneration;
      runtimeController?.abort();
      const controller = new AbortController();
      runtimeController = controller;
      try {
        const data = await api.bootstrap(sessionIdFromLocation(), 60, controller.signal);
        if (authGen !== authGeneration || generation !== sessionGeneration || request !== bootRequest) return;
        const { sessionsById, sessionOrder } = indexSessions(data.sessions?.sessions);
        const detailsById: Record<string, SessionDetail> = {};
        const runsById: Record<string, SessionRun> = {};
        let activeSessionId: string | null = null;
        const provisional = get().composerDrafts[""];
        const restoringNewDraft = !sessionIdFromLocation()
          && Boolean(provisional?.text || provisional?.attachmentsOmitted || provisional?.textOmitted || provisional?.attempt);
        if (data.active_session && !restoringNewDraft) {
          const d = data.active_session;
          activeSessionId = d.session_id;
          detailsById[activeSessionId] = d;
          recentDetails.set(activeSessionId, { detail: d, fetchedAt: Date.now() });
          if (d.active || d.active_turn || d.pending_approval || d.task_plan) {
            runsById[activeSessionId] = runFromDetail(emptyRun(activeSessionId), d);
          }
        } else if (!restoringNewDraft && sessionOrder.length > 0) {
          activeSessionId = sessionOrder[0];
        }

        set({
          booted: true, bootError: null, meta: data.meta,
          slashCatalog: data.slash_catalog ?? { commands: [] },
          permissions: data.permissions ?? null,
          models: data.models ?? { models: [], all: [], default: "" },
          agents: data.agents ?? [],
          sessionsById, sessionOrder, sessionsNextOffset: data.sessions?.next_offset ?? null,
          detailsById, runsById, activeSessionId,
          ...RESET_SESSION_UI,
          ...(activeSessionId ? restorePanel(activeSessionId) : {}),
          selectedModel: activeSessionId ? (data.active_session?.model_override ?? null) : null,
          selectedReasoningEffort: activeSessionId ? (data.active_session?.reasoning_effort ?? null) : null,
          selectedPersonaId: activeSessionId ? (data.active_session?.persona_id || "main") : "main",
          notifications: data.notifications ?? [],
          workInbox: data.work_inbox ?? { attention: [], recent: [] },
        });

        busUnsubscribe?.();
        busUnsubscribe = globalEventBus.subscribe((ev: GlobalEventEnvelope) => {
          if (request !== bootRequest) return;
          if (ev.kind === "sessions_changed" || ev.kind === "session_updated") {
            if (refreshTimer === null) {
              refreshTimer = window.setTimeout(() => { refreshTimer = null; void get().refreshSessions(); }, 250);
            }
          } else if (ev.kind === "resync") {
            if (resyncing) return;
            resyncing = true;
            const gen = sessionGeneration;
            void api.bootstrap(get().activeSessionId, 60, controller.signal).then((res) => {
              if (request !== bootRequest) return;
              set((s) => ({
                meta: res.meta, slashCatalog: res.slash_catalog, models: res.models, agents: res.agents,
                ...indexSessions(res.sessions?.sessions),
                sessionsNextOffset: res.sessions?.next_offset ?? null,
                notifications: res.notifications, workInbox: res.work_inbox,
                ...(gen === sessionGeneration ? { permissions: res.permissions } : {}),
                artifactVersion: s.artifactVersion + 1, liveVersion: s.liveVersion + 1,
              }));
            }).catch(() => {}).finally(() => { if (request === bootRequest) resyncing = false; });
          } else if (ev.kind === "approval_changed" || ev.kind === "job_changed") {
            void sharedRead("work-inbox", () => api.getWorkInbox()).then((workInbox) => {
              if (request === bootRequest) set({ workInbox });
            }).catch(() => {});
            if (ev.kind === "job_changed") void sharedRead("notifications", () => api.getNotifications()).then(({ notifications }) => {
              if (request === bootRequest) set({ notifications });
            }).catch(() => {});
          } else if (ev.kind === "artifact_changed") {
            set((s) => ({ artifactVersion: s.artifactVersion + 1 }));
          } else if (ev.kind === "notification") {
            void sharedRead("notifications", () => api.getNotifications()).then((res) => {
              if (request !== bootRequest) return;
              const known = new Set(get().notifications.map((item) => item.id));
              set({ notifications: res.notifications ?? [] });
              const latest = res.notifications?.find((item) => !known.has(item.id));
              if (latest) get().pushToast({ title: latest.title, body: latest.body, tone: "info", sessionId: latest.session_id ?? undefined });
            }).catch(() => {});
          } else if (ev.kind === "config_changed") {
            void get().refreshConfig();
          }
        });
        globalEventBus.start(data.event_seq ?? 0);

        if (activeSessionId) {
          if (!detailsById[activeSessionId]) {
            await get().openSession(activeSessionId);
          } else {
            const history = get().loadSessionTraces(activeSessionId);
            if (!surfaceFocus.has(activeSessionId)) await history;
            if (generation !== sessionGeneration || request !== bootRequest) return;
            attachSessionStream(activeSessionId, 0, set, get, generation);
            void get().syncSessionEnvironment(activeSessionId, { autoOpen: true });
          }
        }
      } catch (err) {
        if (generation !== sessionGeneration || request !== bootRequest) return;
        set({ booted: true, bootError: err instanceof Error ? err.message : "Failed to initialize Kageha" });
      }
    })().finally(() => { if (bootInFlight === pending) bootInFlight = null; });
    bootInFlight = pending;
    return pending;
  },

  async refreshSessions() {
    const runtime = runtimeGeneration;
    await runAction(get, null, async () => {
      const limit = Math.min(200, Math.max(60, get().sessionOrder.length));
      const res = await sharedRead(`sessions:${limit}`, () => api.listSessions(limit, 0));
      if (runtime !== runtimeGeneration) return;
      set({ ...indexSessions(res.sessions), sessionsNextOffset: res.next_offset ?? null });
    });
  },

  async loadMoreSessions() {
    const { loadingMoreSessions, sessionsNextOffset } = get();
    if (loadingMoreSessions || sessionsNextOffset === null) return;
    set({ loadingMoreSessions: true });
    try {
      const res = await api.listSessions(60, sessionsNextOffset);
      set((s) => {
        const page = indexSessions(res.sessions);
        const seen = new Set(s.sessionOrder);
        const appended = [...new Set(page.sessionOrder)].filter((id) => !seen.has(id));
        return {
          sessionsById: { ...s.sessionsById, ...page.sessionsById },
          sessionOrder: appended.length > 0 ? [...s.sessionOrder, ...appended] : s.sessionOrder,
          sessionsNextOffset: res.next_offset ?? null,
        };
      });
    } catch { /* transient pagination failure ignored */ } finally {
      set({ loadingMoreSessions: false });
    }
  },

  async refreshConfig() {
    const generation = sessionGeneration;
    const runtime = runtimeGeneration;
    await runAction(get, null, async () => {
      const sid = get().activeSessionId;
      const [models, permissions] = await Promise.all([
        sharedRead("models", () => api.getModels()),
        sharedRead(`permissions:${sid}`, () => api.getPermissions(sid)),
      ]);
      if (runtime !== runtimeGeneration) return;
      set({ models, ...(generation === sessionGeneration ? { permissions } : {}) });
    });
  },

  async loadSessionTraces(sessionId) {
    const generation = sessionGeneration;
    const request = Symbol();
    traceRequests.set(sessionId, request);
    try {
      const events: Array<Record<string, unknown>> = [];
      const canResumeTraces = Boolean(
        get().tracesBySession[sessionId]
        && get().runsById[sessionId]?.cursor
        && (surfaceFocus.has(sessionId) || get().uiCommandSeqBySession[sessionId]),
      );
      let after = canResumeTraces ? (traceCursors.get(sessionId) ?? 0) : 0;
      for (;;) {
        const page = await api.getSessionEvents(sessionId, after, 500);
        const batch = page.events ?? [];
        events.push(...batch);
        const lastSeq = batch.reduce((max, ev) => Math.max(max, Number(ev.sequence ?? 0)), after);
        if (typeof page.next_after === "number" && page.next_after > after) {
          after = page.next_after;
        } else {
          after = lastSeq;
        }
        if (!page.has_more || !batch.length) break;
      }
      if (traceRequests.get(sessionId) !== request) return;
      if (after > (traceCursors.get(sessionId) ?? 0)) traceCursors.set(sessionId, after);
      if (!events.length) return;
      // Local navigation (including explicit closes) wins over server history.
      if (generation === sessionGeneration && get().activeSessionId === sessionId && !surfaceFocus.has(sessionId)) {
        let canvasClosed = false;
        for (const event of events) {
          const payload = event.payload as Record<string, unknown> | undefined;
          const turnId = event.turn_id as string | undefined;
          if (event.kind === "ui_command" && payload) {
            if (payload.surface === "canvas") canvasClosed = payload.action === "close";
            get().applyUiCommand({ ...payload, message: undefined } as UiCommand, turnId);
          } else if (event.kind === "canvas_card" && payload && !canvasClosed) {
            set((s) => ({ ...canvasPatch(s, payload, turnId), ...(payload.op !== "clear" ? { stageTabs: addStage(s.stageTabs, "canvas") } : {}) }));
          }
          if (event.kind === "ui_command" || event.kind === "canvas_card") set((s) => ({ uiCommandSeqBySession: { ...s.uiCommandSeqBySession, [sessionId]: Number(event.sequence ?? 0) } }));
        }
      }
      const traces = buildTracesFromEvents(events);
      set((s) => {
        const existing = s.tracesBySession[sessionId] ?? {};
        const merged: Record<string, TurnTrace> = { ...existing };
        for (const [tid, serverTrace] of Object.entries(traces)) merged[tid] = mergeTrace(serverTrace, existing[tid]);
        const budget = events.findLast((event) => event.kind === "request_budget");
        const seq = Number(budget?.sequence ?? 0);
        const hydrateMeter = budget && budget.payload && seq >= (meterSequences.get(sessionId) ?? 0);
        if (hydrateMeter) meterSequences.set(sessionId, seq);
        return {
          tracesBySession: { ...s.tracesBySession, [sessionId]: merged },
          ...(hydrateMeter ? { meterBySession: { ...s.meterBySession, [sessionId]: meterFromBudget(budget.payload as Record<string, unknown>, budget.turn_id as string | undefined) } } : {}),
        };
      });
    } catch { /* optional enrichment */ } finally {
      if (traceRequests.get(sessionId) === request) traceRequests.delete(sessionId);
    }
  },

  async syncSessionEnvironment(sessionId, opts) {
    const generation = sessionGeneration;
    const epoch = opts?.force ? bumpEnvSyncEpoch(sessionId) : (envSyncEpochs.get(sessionId) ?? 0);
    await runAction(get, null, async () => {
      const read = () => api.getSessionState(sessionId);
      const env = opts?.force
        ? await read()
        : await sharedRead(`environment:${sessionId}:${generation}:${epoch}`, read);
      if (generation !== sessionGeneration || (envSyncEpochs.get(sessionId) ?? 0) !== epoch || get().activeSessionId !== sessionId) return;
      const mode = resolveLiveModeFromSurface(env.live_surface, env.selected_target);
      const openHandoff = Array.isArray(env.open_handoffs) ? (env.open_handoffs[0] ?? null) : null;
      const isActive = Boolean(
        get().detailsById[sessionId]?.active || get().detailsById[sessionId]?.active_turn || get().runsById[sessionId]?.status === "streaming",
      );
      set((s) => {
        const prevRun = s.runsById[sessionId] ?? emptyRun(sessionId);
        const shouldOpen = Boolean(opts?.autoOpen && !s.stageTabs.length && !surfaceFocus.has(sessionId) && (openHandoff || (mode && isActive)));
        const handoffChanged = JSON.stringify(prevRun.browserHandoff ?? null) !== JSON.stringify(openHandoff);
        return {
          ...(shouldOpen && mode ? routeSurface(s, mode, "inferred") : {}),
          ...(shouldOpen || handoffChanged ? { liveVersion: s.liveVersion + 1 } : {}),
          ...(handoffChanged ? { runsById: { ...s.runsById, [sessionId]: { ...prevRun, browserHandoff: openHandoff } } } : {}),
        };
      });
    });
  },

  async openSession(sessionId: string) {
    if (get().activeSessionId === sessionId) {
      if (openingSessions.get(sessionId) === sessionGeneration) {
        await pendingReads.get(`open:${sessionGeneration}`);
        return;
      }
      if (activeStreamSessionId === sessionId && get().detailsById[sessionId]) return;
    }
    detachSessionStream();
    const generation = ++sessionGeneration;
    openingSessions.set(sessionId, generation);
    const cached = get().detailsById[sessionId] ?? get().sessionsById[sessionId];
    set({
      activeSessionId: sessionId,
      loadingSessionId: get().detailsById[sessionId] ? null : sessionId,
      selectedModel: cached?.model_override ?? null,
      selectedReasoningEffort: cached?.reasoning_effort ?? null,
      selectedPersonaId: cached?.persona_id ?? "main",
      ...RESET_SESSION_UI,
      ...restorePanel(sessionId),
    });
    if (window.location.pathname !== `/t/${sessionId}`) window.history.replaceState(null, "", `/t/${sessionId}`);
    void sharedRead(`permissions:${sessionId}`, () => api.getPermissions(sessionId)).then((permissions) => { if (generation === sessionGeneration) set({ permissions }); }).catch(() => {});
    const opening = (async () => {
      try {
        await modelSaves.get(sessionId);
        if (generation !== sessionGeneration) return;
        const recent = recentDetails.get(sessionId);
        const cachedDetail = recent && recent.detail === get().detailsById[sessionId] && Date.now() - recent.fetchedAt < 15_000
          ? recent.detail : null;
        const detail = cachedDetail ?? await readSession(sessionId);
        if (generation !== sessionGeneration) return;
        if (!cachedDetail) recentDetails.set(sessionId, { detail, fetchedAt: Date.now() });
        set((s) => ({
          loadingSessionId: s.loadingSessionId === sessionId ? null : s.loadingSessionId,
          ...storeDetail(s, sessionId, detail),
          runsById: { ...s.runsById, [sessionId]: runFromDetail(s.runsById[sessionId] ?? emptyRun(sessionId), detail) },
          selectedModel: detail.model_override ?? null,
          selectedReasoningEffort: detail.reasoning_effort ?? null,
          selectedPersonaId: detail.persona_id || "main",
        }));
        const history = get().loadSessionTraces(sessionId);
        if (!surfaceFocus.has(sessionId)) await history;
        if (generation !== sessionGeneration) return;
        attachSessionStream(sessionId, get().runsById[sessionId]?.cursor ?? 0, set, get, generation);
        void get().syncSessionEnvironment(sessionId, { autoOpen: true });
      } catch (err) {
        if (generation !== sessionGeneration) return;
        set((s) => ({ loadingSessionId: s.loadingSessionId === sessionId ? null : s.loadingSessionId }));
        toastError(get, "Could not load thread", err);
      } finally {
        if (openingSessions.get(sessionId) === generation) openingSessions.delete(sessionId);
      }
    })();
    pendingReads.set(`open:${generation}`, opening);
    try { await opening; }
    finally { pendingReads.delete(`open:${generation}`); }
  },

  async createSession(opts) {
    if (opts?.carryComposerDraft) carryPendingDraft = true;
    if (creatingSession && creatingSessionGeneration === sessionGeneration && creatingSessionAuthGen === authGeneration) {
      return creatingSession;
    }
    carryPendingDraft = Boolean(opts?.carryComposerDraft);
    const authGen = authGeneration;
    const model = carryPendingDraft ? get().selectedModel : null;
    const effort = carryPendingDraft ? get().selectedReasoningEffort : null;
    const personaId = opts?.personaId ?? "main";
    detachSessionStream();
    const generation = ++sessionGeneration;
    creatingSessionGeneration = generation;
    creatingSessionAuthGen = authGen;
    set({ activeSessionId: null, selectedModel: model, selectedReasoningEffort: effort, selectedPersonaId: personaId, loadingSessionId: null, ...RESET_SESSION_UI });
    if (typeof window !== "undefined") window.history.replaceState(null, "", "/");
    const pending = (async () => {
      try {
        const created = await api.createSession({ persona_id: personaId, project: opts?.project ?? undefined });
        if (authGen !== authGeneration) return null;
        const sid = created.session_id;
        const selected = generation === sessionGeneration;
        if (selected) { detachSessionStream(); sessionGeneration += 1; }
        let chosenModel: string | null = null;
        let chosenEffort: string | null = null;
        let urgentPersist = false;
        set((s) => {
          chosenModel = selected ? s.selectedModel : null;
          chosenEffort = selected ? s.selectedReasoningEffort : null;
          const provisional = s.composerDrafts[""];
          const hasProvisional = Boolean(
            provisional && (
              provisional.text || provisional.attachments.length || provisional.uploads
              || provisional.submitting || provisional.requestId || provisional.attempt
              || provisional.sendError || provisional.attachmentsOmitted || provisional.textOmitted
            ),
          );
          let nextDrafts = s.composerDrafts;
          if (selected && (hasProvisional || carryPendingDraft) && provisional) {
            const { "": _drop, ...rest } = s.composerDrafts;
            nextDrafts = { ...rest, [sid]: provisional };
            urgentPersist = Boolean(provisional.attempt || provisional.sendError);
          }
          return {
            sessionsById: {
              ...s.sessionsById,
              [sid]: { session_id: sid, thread_id: created.thread_id, title: created.title ?? null, updated_at: Date.now() / 1000, persona_id: personaId },
            },
            sessionOrder: [sid, ...s.sessionOrder.filter((id) => id !== sid)],
            detailsById: {
              ...s.detailsById,
              [sid]: {
                ...created,
                model_override: chosenModel ?? created.model_override,
                reasoning_effort: chosenEffort ?? created.reasoning_effort ?? null,
                updated_at: Date.now() / 1000,
                messages: [],
              },
            },
            ...(selected ? {
              activeSessionId: sid,
              selectedPersonaId: personaId,
              selectedModel: chosenModel ?? (created.model_override ?? null),
              selectedReasoningEffort: chosenEffort ?? (created.reasoning_effort ?? null),
              composerDrafts: nextDrafts,
              activeView: null,
              searchQuery: "",
              ...RESET_SESSION_UI,
            } : {}),
          };
        });
        syncDraftPersistence(get().composerDrafts, urgentPersist, () => set({ draftStorageAvailable: false }));
        if (selected) {
          const needsModelSave = Boolean(chosenModel && chosenModel !== created.model_override);
          const needsEffortSave = Boolean(chosenEffort && chosenEffort !== (created.reasoning_effort ?? null));
          if (needsModelSave || needsEffortSave) {
            const modelSave = (needsEffortSave
              ? api.setSessionModel(sid, chosenModel, chosenEffort)
              : api.setSessionModel(sid, chosenModel))
              .then(({ model_override, reasoning_effort }) => {
                if (authGen !== authGeneration) return;
                const resolvedEffort = reasoning_effort !== undefined ? reasoning_effort : chosenEffort;
                set((s) => ({
                  ...(s.activeSessionId === sid ? { selectedModel: model_override, selectedReasoningEffort: resolvedEffort } : {}),
                  ...patchSession(s, sid, { model_override, reasoning_effort: resolvedEffort }, true),
                }));
              })
              .catch(() => {})
              .finally(() => { if (modelSaves.get(sid) === modelSave) modelSaves.delete(sid); });
            modelSaves.set(sid, modelSave);
          }
          window.history.replaceState(null, "", `/t/${sid}`);
          attachSessionStream(sid, 0, set, get);
          void get().refreshConfig();
        }
        return sid;
      } catch (err) {
        if (authGen === authGeneration) toastError(get, "Failed to create thread", err);
        return null;
      }
    })().finally(() => {
      if (creatingSession === pending) {
        creatingSession = null;
        creatingSessionGeneration = -1;
        creatingSessionAuthGen = -1;
        carryPendingDraft = false;
      }
    });
    creatingSession = pending;
    return pending;
  },

  async renameSession(sessionId, title) {
    const trimmed = title.trim();
    if (!trimmed) return;
    const prevTitle = get().sessionsById[sessionId]?.title;
    set((s) => patchSession(s, sessionId, { title: trimmed }, true));
    try {
      await api.updateSession(sessionId, { title: trimmed });
    } catch (err) {
      if (prevTitle !== undefined) set((s) => patchSession(s, sessionId, { title: prevTitle }, true));
      toastError(get, "Could not rename thread", err);
    }
  },

  async togglePinSession(sessionId) {
    const current = get().sessionsById[sessionId];
    if (!current) return;
    const pinned = !current.pinned;
    set((s) => patchSession(s, sessionId, { pinned }));
    try {
      await api.updateSession(sessionId, { pinned });
    } catch (err) {
      set((s) => patchSession(s, sessionId, { pinned: !pinned }));
      toastError(get, pinned ? "Could not pin thread" : "Could not unpin thread", err);
    }
  },

  async deleteSession(sessionId, opts) {
    if (get().composerDrafts[sessionId]?.attempt || admissions.has(sessionId)) {
      get().pushToast({ title: "Could not delete thread", body: "Submission status is uncertain. Unlock or wait for the current request first.", tone: "warning", sessionId });
      return;
    }
    const authGen = authGeneration;
    if (get().composerDrafts[sessionId]) {
      get().updateComposerDraft(sessionId, (d) => ({ ...d, deleting: true }));
    }
    try {
      if (opts?.closeFirst) await api.closeSession(sessionId);
      await api.deleteSession(sessionId);
    } catch (err) {
      if (authGen !== authGeneration) return;
      if (get().composerDrafts[sessionId]) {
        get().updateComposerDraft(sessionId, (d) => ({ ...d, deleting: false }));
      }
      const msg = err instanceof Error ? err.message : "Stop the active turn first.";
      if (!opts?.closeFirst && /close the session/i.test(msg)) {
        try {
          await api.closeSession(sessionId);
          await api.deleteSession(sessionId);
        } catch (retryErr) {
          if (authGen === authGeneration) toastError(get, "Could not delete thread", retryErr, { tone: "warning", sessionId, fallback: msg });
          return;
        }
      } else {
        get().pushToast({ title: "Could not delete thread", body: msg, tone: "warning", sessionId });
        return;
      }
    }
    if (authGen !== authGeneration) return;
    const deletingActive = get().activeSessionId === sessionId;
    if (deletingActive) { detachSessionStream(); sessionGeneration += 1; }
    const nextOrder = get().sessionOrder.filter((id) => id !== sessionId);
    recentDetails.delete(sessionId);
    traceCursors.delete(sessionId);
    set((s) => ({
      sessionsById: withoutEntry(s.sessionsById, sessionId), sessionOrder: nextOrder,
      detailsById: withoutEntry(s.detailsById, sessionId), runsById: withoutEntry(s.runsById, sessionId),
      composerDrafts: withoutEntry(s.composerDrafts, sessionId),
      activeSessionId: s.activeSessionId === sessionId ? (nextOrder[0] ?? null) : s.activeSessionId,
    }));
    persistComposerDrafts(get().composerDrafts);
    const nextActive = get().activeSessionId;
    if (deletingActive && nextActive) await get().openSession(nextActive);
  },

  forkSession: (sessionId) => openCreatedSession(get, () => api.forkSession(sessionId), "Thread forked", "Could not fork thread"),

  async archiveSession(sessionId, archived) {
    const prevArchived = get().sessionsById[sessionId]?.archived;
    set((s) => patchSession(s, sessionId, { archived }));
    try {
      await api.updateSession(sessionId, { archived });
      get().pushToast({ title: archived ? "Thread archived" : "Thread restored", tone: "success" });
    } catch (err) {
      if (prevArchived !== undefined) set((s) => patchSession(s, sessionId, { archived: prevArchived }));
      toastError(get, archived ? "Could not archive thread" : "Could not restore thread", err);
    }
  },

  importSession: (file) => openCreatedSession(get, () => api.importSession(file), "Thread imported", "Could not import thread"),

  async setSessionModel(model) {
    const sid = get().activeSessionId;
    const prevModel = get().selectedModel;
    const prevEffort = get().selectedReasoningEffort;
    const effectiveId = model || get().models.default || get().models.default_model || "";
    const supported = (get().models.all ?? []).find((m) => m.id === effectiveId)?.request_capabilities?.reasoning_efforts ?? [];
    const nextEffort = prevEffort && supported.includes(prevEffort) ? prevEffort : null;
    if (!sid) { set({ selectedModel: model, selectedReasoningEffort: nextEffort }); return; }
    if (openingSessions.has(sid) || admissions.has(sid)) return;
    const generation = sessionGeneration;
    const authGen = authGeneration;
    set((s) => ({
      ...(s.activeSessionId === sid ? { selectedModel: model, selectedReasoningEffort: nextEffort } : {}),
      ...patchSession(s, sid, { model_override: model, reasoning_effort: nextEffort }, true),
    }));
    const previous = modelSaves.get(sid);
    const promise = (async () => {
      await previous;
      if (authGen !== authGeneration || generation !== sessionGeneration) return;
      try {
        const { model_override, reasoning_effort } = await api.setSessionModel(sid, model);
        if (authGen !== authGeneration) return;
        const resolvedEffort = reasoning_effort !== undefined ? reasoning_effort : nextEffort;
        set((s) => ({
          ...(generation === sessionGeneration && s.activeSessionId === sid
            ? { selectedModel: model_override, selectedReasoningEffort: resolvedEffort }
            : {}),
          ...patchSession(s, sid, { model_override, reasoning_effort: resolvedEffort }, true),
        }));
      } catch (err) {
        if (authGen === authGeneration) {
          set((s) => ({
            ...(generation === sessionGeneration && s.activeSessionId === sid
              ? { selectedModel: prevModel, selectedReasoningEffort: prevEffort }
              : {}),
            ...patchSession(s, sid, { model_override: prevModel, reasoning_effort: prevEffort }, true),
          }));
          toastError(get, "Could not save model", err, { sessionId: sid });
        }
      }
    })();
    modelSaves.set(sid, promise);
    await promise;
    if (modelSaves.get(sid) === promise) modelSaves.delete(sid);
  },

  async setSessionReasoningEffort(effort) {
    const sid = get().activeSessionId;
    const normalized = effort || null;
    if (!sid) { set({ selectedReasoningEffort: normalized }); return; }
    if (openingSessions.has(sid) || admissions.has(sid)) return;
    const generation = sessionGeneration;
    const authGen = authGeneration;
    const prevEffort = get().selectedReasoningEffort;
    set((s) => ({
      ...(s.activeSessionId === sid ? { selectedReasoningEffort: normalized } : {}),
      ...patchSession(s, sid, { reasoning_effort: normalized }, true),
    }));
    const previous = modelSaves.get(sid);
    const promise = (async () => {
      await previous;
      if (authGen !== authGeneration || generation !== sessionGeneration) return;
      try {
        const { reasoning_effort } = await api.setSessionReasoningEffort(sid, normalized);
        if (authGen !== authGeneration) return;
        const resolvedEffort = reasoning_effort !== undefined ? reasoning_effort : normalized;
        set((s) => ({
          ...(generation === sessionGeneration && s.activeSessionId === sid ? { selectedReasoningEffort: resolvedEffort } : {}),
          ...patchSession(s, sid, { reasoning_effort: resolvedEffort }, true),
        }));
      } catch (err) {
        if (authGen === authGeneration) {
          set((s) => ({
            ...(generation === sessionGeneration && s.activeSessionId === sid ? { selectedReasoningEffort: prevEffort } : {}),
            ...patchSession(s, sid, { reasoning_effort: prevEffort }, true),
          }));
          toastError(get, "Could not save reasoning effort", err, { sessionId: sid });
        }
      }
    })();
    modelSaves.set(sid, promise);
    await promise;
    if (modelSaves.get(sid) === promise) modelSaves.delete(sid);
  },

  setSelectedPersona: (selectedPersonaId) => set({ selectedPersonaId }),

  async sendMessage(text, opts) {
    const message = text.trim();
    if ((!message && !opts?.attachments?.length) || (opts?.attachments?.length ?? 0) > 8) return false;
    const authGen = authGeneration;
    const selectedPersonaId = get().selectedPersonaId;
    let sessionId = get().activeSessionId;
    const isAlternateCaller = typeof opts?.textRevision !== "number";
    const hasDraftContent = (d?: ComposerDraft) => Boolean(d && (d.text || d.attachments.length || d.uploads));
    if (opts?.sessionId && opts.sessionId !== sessionId) return false;
    if (!sessionId) {
      const provisional = get().composerDrafts[""];
      if (provisional?.attempt || provisional?.attachmentsOmitted || provisional?.deleting) return false;
      if (isAlternateCaller && hasDraftContent(provisional)) {
        get().pushToast({ title: "Clear or send your current composer draft first", tone: "info" });
        return false;
      }
      sessionId = await get().createSession({ personaId: selectedPersonaId, carryComposerDraft: true });
      if (authGen !== authGeneration || !sessionId || get().activeSessionId !== sessionId) return false;
    }
    const existingDraft = get().composerDrafts[sessionId];
    if (existingDraft?.attempt || existingDraft?.attachmentsOmitted || existingDraft?.deleting) return false;
    if (isAlternateCaller && hasDraftContent(existingDraft)) {
      get().pushToast({ title: "Clear or send your current composer draft first", tone: "info", sessionId });
      return false;
    }
    const generation = sessionGeneration;
    const current = () => authGen === authGeneration && generation === sessionGeneration && get().activeSessionId === sessionId;
    const waiting = get().runsById[sessionId]?.status;
    if (openingSessions.has(sessionId) || admissions.has(sessionId) || waiting === "streaming" || waiting === "waiting_approval") return false;
    admissions.add(sessionId);
    const sid = sessionId;
    const prior = get().runsById[sid] ?? emptyRun(sid);
    let hadBrowserHandoff = Boolean(prior.browserHandoff);

    try {
      while (modelSaves.has(sid)) await modelSaves.get(sid);
      if (!current()) return false;
      const postWaitDraft = get().composerDrafts[sid];
      if (postWaitDraft?.attempt || postWaitDraft?.attachmentsOmitted || postWaitDraft?.deleting) return false;
      if (isAlternateCaller && hasDraftContent(postWaitDraft)) {
        get().pushToast({ title: "Clear or send your current composer draft first", tone: "info", sessionId: sid });
        return false;
      }
      const status = get().runsById[sid]?.status;
      if (status === "streaming" || status === "waiting_approval") return false;

      const requestId = opts?.clientRequestId || postWaitDraft?.requestId || makeClientRequestId();
      const seededFromCall = isAlternateCaller && !hasDraftContent(postWaitDraft);
      let lockedRevision = opts?.textRevision ?? postWaitDraft?.revision ?? 0;
      const attempt: ComposerAttempt = { id: requestId, textRevision: lockedRevision, kind: "turn" };
      hadBrowserHandoff = Boolean(get().runsById[sid]?.browserHandoff);

      get().updateComposerDraft(sid, (d) => {
        const shouldSeed = seededFromCall && !hasDraftContent(d);
        const nextText = shouldSeed ? text : d.text;
        const nextRevision = nextText !== d.text ? d.revision + 1 : d.revision;
        lockedRevision = typeof opts?.textRevision === "number" ? opts.textRevision : nextRevision;
        attempt.textRevision = lockedRevision;
        return {
          ...d,
          text: nextText,
          attachments: shouldSeed ? (opts?.attachments ?? []) : d.attachments,
          attempt,
          requestId,
          sendError: "",
        };
      });
      if (!isComposerAttemptPersisted(sid, attempt) && !get().allowSendWithoutStorage) {
        get().updateComposerDraft(sid, (d) => (d.attempt?.id === attempt.id ? { ...d, attempt: undefined } : d));
        set({ draftStorageAvailable: false });
        get().pushToast({
          title: "Browser draft storage is unavailable",
          body: "Safe sending is paused until recovery storage works or you choose fallback send.",
          tone: "warning",
          sessionId: sid,
        });
        return false;
      }

      detachSessionStream();
      bumpEnvSyncEpoch(sid);
      const previous = get().runsById[sid] ?? prior;
      const optimisticId = `optimistic-req-${requestId}`;
      const optimisticCreatedAt = Date.now() / 1000;
      set((s) => {
        const detail = s.detailsById[sid] ?? { session_id: sid, updated_at: optimisticCreatedAt, messages: [] };
        return {
          detailsById: {
            ...s.detailsById,
            [sid]: {
              ...detail,
              messages: [...detail.messages, {
                id: optimisticId, role: "user", text: message, attachments: opts?.attachments, created_at: optimisticCreatedAt,
              }],
            },
          },
          runsById: {
            ...s.runsById,
            [sid]: {
              ...previous, status: "streaming", turnId: null, liveText: "", liveThinking: "",
              inlineWidgets: null, activityLabel: "Starting…", tools: {}, toolOrder: [], timeline: [], browserHandoff: null, computerHandoff: null, error: null, failure_code: null, failure_detail: null,
            },
          },
        };
      });
      const res = await api.startTurn({
        session_id: sid, message, model: get().selectedModel,
        ...(get().selectedReasoningEffort ? { reasoning_effort: get().selectedReasoningEffort } : {}),
        persona_id: get().selectedPersonaId,
        attachments: opts?.attachments, mode: opts?.mode ?? null, client_request_id: requestId,
      });
      if (authGen !== authGeneration) return false;
      if (!res.answered_question && (!res.turn_id || (res.session_id && res.session_id !== sid))) {
        throw new Error("Invalid server response");
      }

      const clearAcceptedDraft = (drafts: Record<string, ComposerDraft>): Record<string, ComposerDraft> => {
        const cur = drafts[sid];
        if (!cur) return drafts;
        const canClearText = typeof opts?.textRevision === "number" || seededFromCall;
        const matched = canClearText && cur.revision === lockedRevision;
        const next: ComposerDraft = {
          ...cur,
          text: matched ? "" : cur.text,
          attachments: matched ? cur.attachments.filter((a) => !opts?.attachments?.includes(a)) : cur.attachments,
          requestId: undefined,
          attempt: undefined,
          attachmentsOmitted: false,
          textOmitted: false,
          sendError: "",
        };
        if (!next.text && !next.attachments.length && !next.uploads && !next.submitting) {
          return withoutEntry(drafts, sid);
        }
        return { ...drafts, [sid]: next };
      };

      const reconcileOptimisticUser = (messages: ChatMessage[], replacement: ChatMessage): ChatMessage[] => {
        const idx = messages.findLastIndex((m) => m.id === optimisticId);
        if (idx >= 0) return messages.map((m, i) => (i === idx ? replacement : m));
        return [...messages, replacement];
      };

      if (res.answered_question) {
        const qid = res.answered_question;
        const asked = previous.pendingApproval?.approval_id === qid
          ? previous.pendingApproval
          : (previous.pendingApprovals ?? []).find((a) => a.approval_id === qid) ?? null;
        const resolved = asked ? resolveApproval(previous, qid) : previous;
        const turnId = res.turn_id || resolved.turnId || undefined;
        const summary = res.summary ?? (message.trim() ? {
          id: qid, turn_id: turnId,
          items: [{ question: (asked?.question || asked?.detail || "Question").trim(), answer: message.trim(), write_in: true }],
        } : null);
        set((s) => {
          const detail = s.detailsById[sid] ?? { session_id: sid, updated_at: Date.now() / 1000, messages: [] };
          const cleaned = {
            ...detail,
            messages: detail.messages.filter((m) => m.id !== optimisticId),
            ...(summary && turnId ? { answered_questions: { ...(detail.answered_questions ?? {}), [turnId]: upsertAnsweredQuestion(detail.answered_questions?.[turnId], summary) } } : {}),
          };
          return {
            composerDrafts: clearAcceptedDraft(s.composerDrafts),
            detailsById: { ...s.detailsById, [sid]: cleaned },
            runsById: {
              ...s.runsById,
              [sid]: {
                ...resolved,
                status: res.resumed_live ? "streaming" : (resolved.status === "streaming" ? "idle" : resolved.status),
                turnId: turnId ?? null,
                answeredQuestions: summary ? upsertAnsweredQuestion(resolved.answeredQuestions, summary) : resolved.answeredQuestions,
                ...(res.resumed_live ? { activityLabel: "Continuing with your input…", startedAt: resolved.startedAt ?? Date.now() } : {}),
              },
            },
          };
        });
        persistComposerDrafts(get().composerDrafts);
        if (current()) attachSessionStream(sid, previous.cursor, set, get, generation);
        return true;
      }

      const cursor = res.after_sequence ?? previous.cursor;
      const turnId = res.turn_id!;
      bumpEnvSyncEpoch(sid);
      set((s) => {
        const detail = s.detailsById[sid] ?? { session_id: sid, updated_at: Date.now() / 1000, messages: [] };
        return {
          composerDrafts: clearAcceptedDraft(s.composerDrafts),
          detailsById: {
            ...s.detailsById,
            [sid]: {
              ...detail,
              messages: reconcileOptimisticUser(detail.messages, {
                id: `optimistic-${turnId}`, turn_id: turnId, role: "user",
                text: message, attachments: opts?.attachments, created_at: optimisticCreatedAt,
              }),
            },
          },
          runsById: {
            ...s.runsById,
            [sid]: {
              ...(s.runsById[sid] ?? emptyRun(sid)),
              turnId, cursor, answeredQuestions: [], browserHandoff: null, computerHandoff: null,
            },
          },
        };
      });
      persistComposerDrafts(get().composerDrafts);
      if (current()) attachSessionStream(sid, cursor, set, get, generation);
      return true;
    } catch (err) {
      if (authGen !== authGeneration || (err instanceof ApiError && err.status === 401)) return false;
      const error = err instanceof Error ? err.message : "Failed to send message";
      const reliableRejection = err instanceof ApiError
        && !hadBrowserHandoff
        && !looksLikeVerificationCode(message)
        && ((err.status >= 400 && err.status < 500 && err.status !== 401 && err.status !== 408 && err.status !== 429)
          || (err.status === 503 && err.admission === "rejected"));
      const restoredRun: SessionRun = prior.status === "streaming" ? { ...prior, status: "idle" } : prior;
      set((s) => {
        const existing = s.composerDrafts[sid];
        const cur = existing ?? makeEmptyDraft();
        const shouldSeed = !existing && typeof opts?.textRevision !== "number";
        const seededText = shouldSeed ? text : cur.text;
        const seededAtts = shouldSeed ? (opts?.attachments ?? []) : cur.attachments;
        const nextDraft: ComposerDraft = {
          ...cur,
          text: seededText,
          revision: seededText !== cur.text ? cur.revision + 1 : cur.revision,
          attachments: seededAtts,
          sendError: error,
          ...(reliableRejection ? { attempt: undefined, requestId: undefined, recoveryExpiresAt: Date.now() + 24 * 60 * 60 * 1000 } : {}),
        };
        const optPrefix = `optimistic-req-${cur.requestId ?? opts?.clientRequestId ?? ""}`;
        const prevDetail = s.detailsById[sid];
        const nextDetailsById = prevDetail && prevDetail.messages.some((m) => m.id?.startsWith("optimistic-req-"))
          ? {
              ...s.detailsById,
              [sid]: {
                ...prevDetail,
                messages: prevDetail.messages.filter((m) => m.id !== optPrefix && !m.id?.startsWith("optimistic-req-")),
              },
            }
          : s.detailsById;
        return {
          composerDrafts: { ...s.composerDrafts, [sid]: nextDraft },
          detailsById: nextDetailsById,
          runsById: { ...s.runsById, [sid]: restoredRun },
        };
      });
      if (!persistComposerDrafts(get().composerDrafts)) set({ draftStorageAvailable: false });
      if (current()) attachSessionStream(sid, prior.cursor, set, get, generation);
      get().pushToast({ title: reliableRejection ? "Send rejected" : "Send failed", body: error, tone: "error", sessionId: sid });
      return false;
    } finally {
      admissions.delete(sid);
    }
  },

  async steerMessage(text) {
    const authGen = authGeneration;
    const sid = get().activeSessionId;
    const trimmed = text.trim();
    if (!sid || !trimmed) return;
    const turnId = get().runsById[sid]?.turnId ?? null;
    const clientMsgId = makeClientRequestId();
    set((s) => updateDetail(s, sid, (detail) => ({
      ...detail,
      messages: [...(detail.messages ?? []), {
        id: clientMsgId, message_id: clientMsgId, turn_id: turnId ?? undefined,
        role: "user", text: trimmed, steering: "pending",
      }],
    })));
    try {
      const res = await api.steerTurn(sid, trimmed, turnId, clientMsgId);
      if (authGen !== authGeneration) return;
      const messageId = res.message_id ?? clientMsgId;
      if (messageId !== clientMsgId) {
        set((s) => updateDetail(s, sid, (detail) => ({
          ...detail,
          messages: (detail.messages ?? []).map((m) => (m.id === clientMsgId ? { ...m, id: messageId, message_id: messageId } : m)),
        })));
      }
    } catch (err) {
      if (authGen === authGeneration) {
        set((s) => updateDetail(s, sid, (detail) => ({
          ...detail,
          messages: (detail.messages ?? []).filter((m) => m.id !== clientMsgId),
        })));
      }
      throw err;
    }
  },

  async cancelTurn() {
    const sid = get().activeSessionId;
    if (!sid) return;
    const run = get().runsById[sid];
    const turnId = run?.turnId ?? run?.pendingApproval?.turn_id ?? null;
    set((s) => ({ runsById: { ...s.runsById, [sid]: { ...(s.runsById[sid] ?? emptyRun(sid)), activityLabel: "Stopping…" } } }));
    await api.cancelTurn(sid, turnId).catch(() => {});
  },

  async decideApproval(approvalId, approved, scope = "once", reason) {
    const sid = get().activeSessionId;
    const prevRun = sid ? get().runsById[sid] : undefined;
    if (sid && prevRun) {
      set((s) => (s.runsById[sid] ? { runsById: { ...s.runsById, [sid]: resolveApproval(s.runsById[sid], approvalId) } } : {}));
    }
    try {
      await api.decideApproval(approvalId, approved, scope, reason);
    } catch (err) {
      if (sid && prevRun) {
        set((s) => ({ runsById: { ...s.runsById, [sid]: prevRun } }));
      }
      throw err;
    }
  },

  async answerQuestion(sessionId, questionId, payload) {
    const authGen = authGeneration;
    const res = await api.answerQuestion(sessionId, questionId, payload);
    if (authGen !== authGeneration) return;
    set((s) => {
      const run = s.runsById[sessionId] ?? emptyRun(sessionId);
      const asked = run.pendingApproval?.approval_id === questionId
        ? run.pendingApproval
        : (run.pendingApprovals ?? []).find((a) => a.approval_id === questionId) ?? null;
      const nextRun = resolveApproval(run, questionId);
      const turnId = res.turn_id || run.turnId || asked?.turn_id || undefined;
      const summary = res.summary ?? null;
      return {
        runsById: {
          ...s.runsById,
          [sessionId]: {
            ...nextRun,
            status: nextRun.status === "waiting_approval" ? nextRun.status : "streaming",
            turnId: turnId ?? nextRun.turnId,
            answeredQuestions: summary ? upsertAnsweredQuestion(nextRun.answeredQuestions, summary) : nextRun.answeredQuestions,
            activityLabel: payload.skip ? "Continuing without answer…" : "Continuing with your input…",
            startedAt: nextRun.startedAt ?? Date.now(),
          },
        },
        ...recordAnsweredInDetail(s, sessionId, turnId, summary),
      };
    });
  },

  async loadSessionPreview(sessionId) {
    const previous = get().previewBySession[sessionId];
    const request = Symbol();
    previewRequests.set(sessionId, request);
    try {
      const { preview } = await api.getSessionPreview(sessionId);
      set((s) => previewRequests.get(sessionId) === request && s.previewBySession[sessionId] === previous ? { previewBySession: { ...s.previewBySession, [sessionId]: preview ?? null } } : {});
    } catch { /* ignore */ }
  },

  async openPreviewInInspector(sessionId, payload) {
    return runAction(get, "Could not open app preview", async () => {
      const { preview } = await api.openSessionPreview(sessionId, payload);
      set((s) => ({
        ...routeSurface(s, "preview"),
        previewBySession: { ...s.previewBySession, [sessionId]: preview },
        inspectorMode: s.inspectorMode === "fullscreen" ? "fullscreen" : "wide",
        sidebarOpen: collapseSidebar(1700) ? false : s.sidebarOpen,
      }));
      return preview;
    });
  },

  async closeSessionPreview(sessionId, stopJob = false) {
    await runAction(get, "Could not close preview", async () => {
      await api.closeSessionPreview(sessionId, stopJob);
      set((s) => ({ previewBySession: { ...s.previewBySession, [sessionId]: null } }));
      get().closeStageTab("preview");
    });
  },

  setTheme(theme) {
    if (typeof document !== "undefined") document.documentElement.setAttribute("data-theme", theme);
    try { localStorage.setItem("kageha.theme", theme); } catch { /* ignore */ }
    set({ theme });
  },

  toggleTheme: () => get().setTheme(get().theme === "dark" ? "light" : "dark"),
  setSidebarOpen(sidebarOpen) {
    try { localStorage.setItem("kageha.sidebarOpen", String(sidebarOpen)); } catch { /* ignore */ }
    set({ sidebarOpen });
  },
  setSidebarWidth(width) {
    const sidebarWidth = clampSidebarWidth(width);
    try { localStorage.setItem("kageha.sidebarWidth", String(sidebarWidth)); } catch { /* ignore */ }
    set({ sidebarWidth });
  },

  setInspectorOpen(inspectorOpen, tab) {
    set((s) => {
      lockSurface(s);
      const target = tab ?? s.inspectorTab;
      return inspectorOpen ? routeSurface(s, target === "live" ? s.liveMode : target) : { inspectorOpen };
    });
  },
  openStageTab: (stage) => set((s) => routeSurface(s, stage)),
  closeStageTab(stage) {
    set((s) => {
      lockSurface(s);
      const remaining = s.stageTabs.filter((id) => id !== stage);
      const active = s.inspectorTab === "live" ? s.liveMode : s.inspectorTab;
      const next = remaining.at(-1);
      return {
        stageTabs: remaining,
        ...(!next ? { inspectorOpen: false } : active === stage ? { inspectorTab: isLiveStage(next) ? "live" : next, liveMode: isLiveStage(next) ? next : s.liveMode } : {}),
        ...(s.agentActiveSurface === stage ? { agentActiveSurface: null, agentSurfaceLabel: null } : {}),
      };
    });
  },
  setInspectorWidth: (w) => set({ inspectorWidth: Math.max(340, Math.min(1400, Math.round(w))) }),
  setInspectorMode: (inspectorMode) =>
    set(() => ({ inspectorMode, ...(inspectorMode === "wide" && collapseSidebar(1700) ? { sidebarOpen: false } : {}) })),

  applyUiCommand(command, turnId) {
    const { action, surface, path, line, block_id, panel_size, sidebar, message, tone } = command;
    const sessionId = get().activeSessionId;
    const { inspectorMode, inspectorWidth } = parsePanelSize(panel_size);
    const layout = {
      ...(inspectorMode ? { inspectorMode } : {}), ...(inspectorWidth ? { inspectorWidth } : {}), ...sidebarPatch(sidebar),
    };
    if (action === "toast") {
      set(layout);
      if (message) get().pushToast({ title: message, tone: tone ?? "info" });
    } else if (action === "close") {
      if (surface) get().closeStageTab(surface);
      set((s) => {
        lockSurface(s, turnId);
        return { ...layout, ...(!surface ? { inspectorOpen: false, agentActiveSurface: null, agentSurfaceLabel: null } : {}) };
      });
    } else if (action === "layout") {
      set({ ...layout, ...(panel_size ? { inspectorOpen: true } : {}) });
    } else if (action === "open" || action === "focus") {
      const target = surface ?? (command.preview || command.preview_dir || command.preview_port ? "preview" : path ? "files" : block_id ? "canvas" : undefined);
      set((s) => ({
        ...(target ? routeSurface(s, target, "agent", turnId) : { inspectorOpen: true }),
        ...(s.activeSessionId && command.preview ? { previewBySession: { ...s.previewBySession, [s.activeSessionId]: command.preview } } : {}),
        ...(path ? { selectedFilePath: path, selectedFileLine: line ?? null } : {}),
        ...(block_id ? { selectedCanvasCardId: block_id, canvasFocusNonce: s.canvasFocusNonce + 1 } : {}),
        ...(inspectorMode === "wide" && collapseSidebar(1700) ? { sidebarOpen: false } : {}),
        ...layout,
      }));
    }
    if (sessionId && action !== "close" && (surface === "preview" || command.preview || command.preview_dir || command.preview_port)) {
      void get().loadSessionPreview(sessionId);
    }
  },
  openFileInInspector: (path, line = null) => set((s) => ({ ...routeSurface(s, "files"), selectedFilePath: path, selectedFileLine: line })),
  openLightbox: (lightboxImage) => set({ lightboxImage }),
  closeLightbox: () => set({ lightboxImage: null }),
  setActiveView: (activeView) => set({ activeView }),
  setCommandPaletteOpen: (commandPaletteOpen) => set({ commandPaletteOpen }),
  setSearchQuery: (searchQuery) => set({ searchQuery }),
  setComposerDraft: (text) => get().updateComposerDraft(get().activeSessionId, (d) => ({ ...d, text: text ?? "", requestId: undefined, sendError: "" })),
  updateComposerDraft(sessionId, update) {
    const key = sessionId ?? "";
    let urgent = false;
    set((s) => {
      const prev = s.composerDrafts[key] ?? makeEmptyDraft();
      const updated = update(prev);
      const edited = updated.text !== prev.text || updated.attachments !== prev.attachments;
      const unlocked = Boolean(prev.attempt) && !updated.attempt;
      const revision = updated.text !== prev.text ? prev.revision + 1 : updated.revision;
      const next: ComposerDraft = {
        ...updated,
        owner: updated.owner || prev.owner || nextDraftOwner(),
        revision,
        ...((edited || unlocked) ? { recoveryExpiresAt: Date.now() + 24 * 60 * 60 * 1000 } : {}),
      };
      urgent = Boolean(next.attempt) !== Boolean(prev.attempt)
        || next.sendError !== prev.sendError
        || next.deleting !== prev.deleting
        || Boolean(prev.attachmentsOmitted && !next.attachmentsOmitted);
      const isEmpty = !next.attempt && !next.text && !next.attachments.length && !next.uploads
        && !next.submitting && !next.requestId && !next.attachmentsOmitted && !next.textOmitted && !next.sendError && !next.deleting;
      return {
        composerDrafts: isEmpty ? withoutEntry(s.composerDrafts, key) : { ...s.composerDrafts, [key]: next },
      };
    });
    syncDraftPersistence(get().composerDrafts, urgent, () => set({ draftStorageAvailable: false }));
  },
  unlockComposerAttempt(sessionId) {
    get().updateComposerDraft(sessionId, (d) => ({ ...d, attempt: undefined, requestId: undefined, sendError: "" }));
  },
  enableSendWithoutStorage() {
    set({ allowSendWithoutStorage: true });
  },
  pushToast(toast) {
    const id = `toast-${Date.now()}-${Math.random().toString(36).slice(2, 6)}`;
    set((s) => ({ toasts: [...s.toasts.slice(-4), { ...toast, id }] }));
    if (typeof window !== "undefined") window.setTimeout(() => get().dismissToast(id), 5500);
  },
  dismissToast: (id) => set((s) => ({ toasts: s.toasts.filter((t) => t.id !== id) })),
  async markNotificationRead(id) {
    set((s) => ({ notifications: s.notifications.filter((n) => n.id !== id) }));
    await api.markNotificationRead(id).catch(() => {});
  },
}));

// Persist navigation only; streamed tokens and work traces never enter localStorage.
useAppStore.subscribe((state, previous) => {
  const sid = state.activeSessionId;
  if (!sid || sid !== previous.activeSessionId) return;
  if (
    PANEL_FIELDS.every((key) => state[key] === previous[key])
    && state.previewBySession[sid] === previous.previewBySession[sid]
    && state.uiCommandSeqBySession[sid] === previous.uiCommandSeqBySession[sid]
  ) return;
  const next = panelNavigation(state, sid);
  try { localStorage.setItem(PANEL_KEY + sid, JSON.stringify(next)); } catch { /* storage can be unavailable */ }
});

function invalidateAuthState() {
  authGeneration += 1;
  sessionGeneration += 1;
  bootRequest += 1;
  bootInFlight = null;
  creatingSession = null;
  creatingSessionGeneration = -1;
  creatingSessionAuthGen = -1;
  carryPendingDraft = false;
  runtimeController?.abort();
  detachSessionStream();
  recentDetails.clear();
  traceCursors.clear();
  modelSaves.clear();
  openingSessions.clear();
  admissions.clear();
  clearComposerRecovery();
  useAppStore.setState({ composerDrafts: {}, loadingSessionId: null, draftStorageAvailable: true });
}

if (typeof window !== "undefined") {
  window.addEventListener("pagehide", flushComposerDraftPersistence);
  window.addEventListener("beforeunload", flushComposerDraftPersistence);
  window.addEventListener("kageha-auth-changed", invalidateAuthState);
  window.addEventListener("storage", (event) => {
    if (event.key === LOGOUT_BROADCAST_KEY && event.newValue && hasNewLogoutBroadcast()) invalidateAuthState();
  });
  window.addEventListener("focus", () => { if (hasNewLogoutBroadcast()) invalidateAuthState(); });
  document.addEventListener("visibilitychange", () => {
    if (document.visibilityState === "visible" && hasNewLogoutBroadcast()) invalidateAuthState();
  });
}
