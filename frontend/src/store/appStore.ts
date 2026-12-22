import { create } from "zustand";
import { api, ApiError, makeClientRequestId } from "../lib/api";
import {
  clearComposerRecovery, consumeLogoutCookie, persistComposerDrafts, restoreComposerDrafts,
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

function parsePanelSize(size?: string): { inspectorMode?: InspectorMode; inspectorWidth?: number; inspectorWidthManual?: boolean } {
  const inspectorMode: InspectorMode | undefined =
    size === "fullscreen" ? "fullscreen" : size === "wide" ? "wide" : size === "default" || size === "compact" ? "default" : undefined;
  return {
    inspectorMode,
    inspectorWidth: size === "compact" ? 380 : size === "default" ? 440 : undefined,
    inspectorWidthManual: size === "compact" ? true : size === "default" ? false : undefined,
  };
}

export interface SpatialTarget {
  kind: "block" | "inline-block" | "message" | "file" | "surface" | "desktop";
  id: string;
  label: string;
  selector: string;
  region?: string;
  boardVersion?: number;
  windowId?: number;
  app?: string;
  title?: string;
  rect?: [number, number, number, number];
  previewUrl?: string;
  attachment?: Record<string, unknown>;
}
export interface AgentEcho { selector: string; nonce: number }
const echoSel = (attr: string, val: string) => `[${attr}=${JSON.stringify(val)}]`;

const RESET_SESSION_UI = {
  stageTabs: [] as StageTabId[],
  agentActiveSurface: null as AgentSurface | null,
  selectedFilePath: null as string | null,
  selectedFileLine: null as number | null,
  selectedCanvasCardId: null as string | null,
  changedCanvasCardIds: [] as string[],
  spatialArmed: false,
  spatialTargets: [] as SpatialTarget[],
  agentEcho: null as AgentEcho | null,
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

function canvasPatch(s: AppState, payload: Record<string, unknown>, turnId?: string, live = false): Partial<AppState> {
  const changed = Array.isArray(payload?.changed) ? payload.changed.filter((id): id is string => typeof id === "string") : [];
  const focus = typeof payload?.focus === "string" ? payload.focus : null;
  const panel = payload?.panel as { open?: boolean; size?: string } | undefined;
  const { inspectorMode, inspectorWidth, inspectorWidthManual } = parsePanelSize(panel?.size);
  const echoId = live && payload.op !== "clear" ? (focus ?? changed[0] ?? null) : null;
  return {
    ...(payload.op !== "clear" || panel?.open === true ? routeSurface(s, "canvas", "inferred", turnId, {
      ...(panel?.open === false ? { inspectorOpen: false } : {}),
      ...(inspectorMode ? { inspectorMode } : {}), ...(inspectorWidth ? { inspectorWidth } : {}),
      ...(inspectorWidthManual !== undefined ? { inspectorWidthManual } : {}),
    }) : {}),
    selectedCanvasCardId: focus,
    ...(focus ? { canvasFocusNonce: s.canvasFocusNonce + 1 } : {}),
    changedCanvasCardIds: changed,
    ...(echoId ? { agentEcho: { selector: echoSel("data-block-id", echoId), nonce: (s.agentEcho?.nonce ?? 0) + 1 } } : {}),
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
      inspectorWidthManual: typeof saved.inspectorWidth === "number" && saved.inspectorWidth !== 440,
      previewBySession: { ...useAppStore.getState().previewBySession, [sid]: saved.preview ?? null },
      uiCommandSeqBySession: { ...useAppStore.getState().uiCommandSeqBySession, [sid]: saved.uiCommandSeq || 0 },
    };
  } catch { return { inspectorOpen: false }; }
}

function meterFromBudget(payload: Record<string, unknown>, turnId?: string): TurnMeter {
  const number = (key: string) => typeof payload[key] === "number" && Number.isFinite(payload[key]) ? Math.max(0, payload[key] as number) : undefined;
  return {
    executionMode: (payload.execution_policy as {mode?:string} | null)?.mode,
    executionReason: (payload.execution_policy as {reason?:string} | null)?.reason,
    remainingMs: number("remaining_duration_ms"),
    turnId, modelCalls: number("used_model_calls") ?? 0, maxModelCalls: number("max_model_calls"),
    inputReports: number("input_usage_calls"), outputReports: number("output_usage_calls"),
    cacheReports: number("cache_usage_calls"),
    inputTokens: number("input_usage_calls") === 0 ? undefined : number("reported_input_tokens"),
    outputTokens: number("output_usage_calls") === 0 ? undefined : number("reported_output_tokens"),
    cachedTokens: number("cache_usage_calls") === 0 ? undefined : number("cached_tokens"),
    contextTokens: number("last_call_input_tokens"),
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
  if (s.includes("computer") || s.includes("desktop") || s === "local_mac" || s === "local_x11") return "computer";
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
  const byTurn: Record<string, { toolsById: Record<string, ToolCall>; toolOrder: string[]; timeline: WorkTimelineEntry[]; reasoning: string; durationSec?: number; taskPlan?: TaskPlan }> = {};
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
    } else if (kind === "request_budget") {
      // Tool timestamps only cover tool execution, not the whole turn.
      const ms = (ev.payload as { active_duration_ms?: unknown } | null)?.active_duration_ms;
      if (typeof ms === "number" && Number.isFinite(ms) && ms > 0) ensure(turnId).durationSec = ms / 1000;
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
        const offset = typeof payload.offset === "number" ? payload.offset : null;
        if (payload.state === "delta" && text) {
          b.reasoning = offset === 0 && b.reasoning.trim() && !b.reasoning.endsWith("\n\n")
            ? `${b.reasoning.replace(/\n+$/, "")}\n\n${text.trimStart()}`
            : b.reasoning + text;
        }
        else if (payload.state === "completed") b.reasoning = text || (typeof payload.summary === "string" ? payload.summary : b.reasoning);
        else if (payload.state === "discarded") b.reasoning = "";
      }
    }
  }

  const out: Record<string, TurnTrace> = {};
  for (const [turnId, b] of Object.entries(byTurn)) {
    const tools = b.toolOrder.map((id) => b.toolsById[id]).filter(Boolean);
    const durationSec = b.durationSec;
    if (tools.length > 0 || b.reasoning.trim() || b.timeline.length > 0 || b.taskPlan || durationSec) {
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
const findApproval = (run: SessionRun, id: string) => approvalsFor(run).find((a) => a.approval_id === id) ?? null;
const isStaleApiError = (err: unknown): err is ApiError => err instanceof ApiError && (err.status === 404 || err.status === 409);

function withApprovals(run: SessionRun, approvals: ApprovalRequest[]): SessionRun {
  const blocking = approvals.find((a) => a.nonblocking !== true);
  return {
    ...run, pendingApprovals: approvals, pendingApproval: blocking ?? approvals[0] ?? null,
    status: blocking ? "waiting_approval" : run.status === "waiting_approval" ? (run.turnId ? "streaming" : "idle") : run.status,
  };
}

function runFromDetail(run: SessionRun, detail: SessionDetail) {
  const turnId = detail.active_turn?.turn_id ?? null;
  const sameTurn = turnId === run.turnId;
  const approval = detail.pending_approval;
  const approvals = approval ? [...(sameTurn && turnId ? approvalsFor(run).filter((a) => a.approval_id !== approval.approval_id && (!a.turn_id || a.turn_id === turnId)) : []), approval] : [];
  return withApprovals({
    ...run, turnId, status: detail.active || turnId ? "streaming" : "idle",
    startedAt: turnId ? (sameTurn && run.startedAt ? run.startedAt : Date.now()) : undefined,
    activityLabel: turnId && sameTurn ? run.activityLabel : null,
    liveText: turnId ? detail.live_message || (sameTurn ? run.liveText : "") : "",
    liveThinking: turnId && sameTurn ? run.liveThinking : "",
    tools: turnId && sameTurn ? run.tools : {}, toolOrder: turnId && sameTurn ? run.toolOrder : [], timeline: turnId && sameTurn ? (run.timeline ?? []) : [],
    browserHandoff: turnId && !sameTurn ? (run.browserHandoff?.turn_id === turnId ? run.browserHandoff : null) : (run.browserHandoff ?? null),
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
  withApprovals({ ...run, workers: run.workers.map((w) => (w.pending_approval?.approval_id === id ? { ...w, pending_approval: null } : w)) }, approvalsFor(run).filter((a) => a.approval_id !== id));

const dismissApprovalInState = (s: AppState, sid: string, id: string): Partial<AppState> => ({
  ...(s.runsById[sid] ? { runsById: { ...s.runsById, [sid]: resolveApproval(s.runsById[sid], id) } } : {}),
  ...updateDetail(s, sid, (d) => (d.pending_approval?.approval_id === id ? { ...d, pending_approval: null } : d)),
});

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

const readStorage = (key: string): string | null => { try { return localStorage.getItem(key); } catch { return null; } };
const writeStorage = (key: string, val: string): void => { try { localStorage.setItem(key, val); } catch { /* ignore */ } };
const clampSidebarWidth = (width: number) => Math.max(220, Math.min(380, Math.round(width)));
const EMPTY_LIVE_TURN = { liveText: "", liveThinking: "", inlineWidgets: null, tools: {}, toolOrder: [], timeline: [], browserHandoff: null, computerHandoff: null, error: null, failure_code: null, failure_detail: null };
const turnBasePayload = (get: () => AppState, sid: string, message: string) => ({
  session_id: sid, message, model: get().selectedModel,
  ...(get().selectedReasoningEffort ? { reasoning_effort: get().selectedReasoningEffort } : {}),
  ...(get().harnessMode !== "auto" ? { harness_mode: get().harnessMode } : {}),
  persona_id: get().selectedPersonaId,
});

function initialSidebarWidth(): number {
  const width = Number(readStorage("kageha.sidebarWidth") ?? 260);
  return Number.isFinite(width) ? clampSidebarWidth(width) : 260;
}

function initialSidebarOpen(): boolean {
  if (typeof window === "undefined") return true;
  if (window.innerWidth < 900) return false;
  const raw = readStorage("kageha.sidebarOpen");
  return raw === "false" ? false : true;
}

function initialHarnessMode(): "auto" | "freehand" {
  return readStorage("kageha.harnessMode") === "freehand" ? "freehand" : "auto";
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

export interface ComposerDraft {
  owner: string;
  revision: number;
  text: string;
  attachments: Attachment[];
  uploads: number;
  submitting: boolean;
  operation?: string;
  sendError?: string;
  deleting?: boolean;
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
  return Object.fromEntries(
    Object.entries(restoreComposerDrafts()).map(([key, text]) => [key, { ...makeEmptyDraft(), text }]),
  );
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
  activeSessionId: string | null; selectedModel: string | null; selectedReasoningEffort: string | null; selectedPersonaId: string; harnessMode: "auto" | "freehand";
  composerDrafts: Record<string, ComposerDraft>;
  updateComposerDraft: (sessionId: string | null, update: (draft: ComposerDraft) => ComposerDraft) => void;
  notifications: NotificationItem[]; workInbox: WorkInboxSnapshot;
  artifactVersion: number; liveVersion: number; toasts: ToastItem[];
  theme: ThemeMode; sidebarOpen: boolean; sidebarWidth: number; inspectorOpen: boolean; inspectorTab: InspectorTab;
  liveMode: LiveMode; stageTabs: StageTabId[]; agentActiveSurface: AgentSurface | null;
  inspectorWidth: number; inspectorWidthManual: boolean; inspectorMode: InspectorMode;
  selectedFilePath: string | null; selectedFileLine: number | null;
  selectedCanvasCardId: string | null; canvasFocusNonce: number; changedCanvasCardIds: string[];
  spatialArmed: boolean; spatialTargets: SpatialTarget[]; agentEcho: AgentEcho | null;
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
  executionMode: "auto" | "standard" | "persistent";
  setHarnessMode: (mode: "auto" | "freehand") => void;
  setSelectedPersona: (personaId: string) => void;
  sendMessage: (text: string, opts?: { attachments?: Attachment[]; mode?: string | null; sessionId?: string; clientRequestId?: string; textRevision?: number }) => Promise<boolean>;
  resumeTurn: (sessionId: string, turnId: string, opts?: { label?: string; taskPlan?: TaskPlan | null }) => Promise<boolean>;
  steerMessage: (text: string, opts?: { attachments?: Attachment[]; messageId?: string }) => Promise<void>;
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
  resetInspectorWidth: () => void;
  setInspectorMode: (mode: InspectorMode) => void;
  applyUiCommand: (command: UiCommand, turnId?: string, live?: boolean) => void;
  setSpatialArmed: (armed: boolean) => void;
  setSpatialTargets: (targets: SpatialTarget[]) => void;
  addSpatialTarget: (target: SpatialTarget) => void;
  removeSpatialTarget: (index: number) => void;
  clearSpatial: () => void;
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
  fromSnapshot = false,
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
      const nextChunk = !prev && field === "liveThinking" ? chunk.replace(/^\n+/, "") : chunk;
      return withApprovals({
        ...r, status: "streaming", turnId: t.turnId, startedAt: t.startedAt,
        ...(t.isNewTurn ? { timeline: [], tools: {}, toolOrder: [], browserHandoff: null, computerHandoff: null } : {}),
        [field]: prev + nextChunk,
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
      updateRun((r) => {
        const resuming = r.status === "idle" && Boolean(label && /^(continuing|resuming)/i.test(label));
        if (!resuming) return { ...r, activityLabel: label };
        const t = beginTurnPatch(r, turnId);
        return {
          ...r, status: "streaming", turnId: t.turnId, startedAt: t.startedAt, activityLabel: label,
          ...(t.isNewTurn ? { liveText: "", liveThinking: "", tools: {}, toolOrder: [], timeline: [], browserHandoff: null, computerHandoff: null, error: null, failure_code: null, failure_detail: null } : {}),
        };
      });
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
      updateRun((r) => {
        if (r.taskPlan && r.taskPlan.turn_id === plan.turn_id && plan.revision < r.taskPlan.revision) return r;
        const starting = r.status === "idle" && Boolean(plan.turn_id && plan.turn_id !== r.turnId && plan.steps.some((s) => s.status === "in_progress"));
        if (!starting) return { ...r, taskPlan: plan };
        const t = beginTurnPatch(r, plan.turn_id);
        return {
          ...r, status: "streaming", turnId: t.turnId, startedAt: t.startedAt, taskPlan: plan,
          ...(t.isNewTurn ? { liveText: "", liveThinking: "", tools: {}, toolOrder: [], timeline: [], error: null, failure_code: null, failure_detail: null } : {}),
        };
      });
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
    onArtifactChanged: (payload, turnId, replay) => {
      if (!current()) return;
      set((s) => ({ ...canvasPatch(s, payload ?? {}, turnId, !replay), artifactVersion: s.artifactVersion + 1 }));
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
    onUiCommand: (command, turnId, replay) => { if (current()) get().applyUiCommand(command, turnId, !replay); },
    onUiCommandCursor: (seq) => { if (current()) set((s) => ({ uiCommandSeqBySession: { ...s.uiCommandSeqBySession, [sessionId]: seq } })); },
    onBudget: (payload, turnId, seq) => {
      if (!current() || seq < (meterSequences.get(sessionId) ?? 0)) return;
      meterSequences.set(sessionId, seq);
      set((s) => ({ meterBySession: { ...s.meterBySession, [sessionId]: meterFromBudget(payload, turnId) } }));
    },
    onWarning: (kind, payload) => {
      if (current()) get().pushToast({ title: kind === "disk_low" ? "Disk space low" : "Component unavailable", body: String(payload.detail ?? payload.message ?? payload.reason ?? payload.component ?? ""), tone: "warning", sessionId });
    },
    onUserInject: (message, messageId, turnId, attachments) => {
      if (!current()) return;
      set((s) => updateDetail(s, sessionId, (detail) => {
        const msgs = detail.messages ?? [];
        const matchIdx = msgs.findIndex(
          (m) => m.role === "user" && (messageId ? (m.id === messageId || m.message_id === messageId) : (m.steering === "pending" && m.text === message)),
        );
        const attPatch = attachments?.length ? { attachments } : {};
        const nextMessages = matchIdx >= 0
          ? msgs.map((m, i) => (i === matchIdx ? { ...m, steering: "applied" as const, ...(messageId ? { message_id: messageId } : {}), ...attPatch } : m))
          : [...msgs, { id: messageId ?? `inject-${Date.now()}`, message_id: messageId, turn_id: turnId, role: "user" as const, text: message, ...attPatch, steering: "applied" as const }];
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
      const meter = get().meterBySession[sessionId];
      const liveDurationSec = meter?.turnId === turnId && meter.activeMs
        ? meter.activeMs / 1000
        : finishing?.startedAt ? Math.max(0, (Date.now() - finishing.startedAt) / 1000) : undefined;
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
        const waitingInput = resultStatus === "waiting_input";
        const nextRun: SessionRun = withApprovals({
          ...prevRun, ...failure, status: waitingInput && hasBlockingApproval ? "waiting_approval" : "idle",
          activityLabel: null, startedAt: undefined, liveText: "", liveThinking: "",
          inlineWidgets: null, answeredQuestions: [], tools: {}, toolOrder: [], timeline: [],
          ...(resultStatus === "cancelled" ? { browserHandoff: null } : {}),
        }, waitingInput ? approvalsFor(prevRun) : []);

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
  stream.start(true, fromSnapshot);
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

type SetState = (fn: Partial<AppState> | ((s: AppState) => Partial<AppState>)) => void;

async function patchSessionOptimistic(
  get: () => AppState, set: SetState, sid: string,
  patch: { title?: string; pinned?: boolean; archived?: boolean },
  rollback: Partial<Omit<SessionSummary, "task_plan">> | undefined,
  errorTitle: string, opts?: { includeDetail?: boolean; successTitle?: string },
) {
  set((s) => patchSession(s, sid, patch, opts?.includeDetail));
  try {
    await api.updateSession(sid, patch);
    if (opts?.successTitle) get().pushToast({ title: opts.successTitle, tone: "success" });
  } catch (err) {
    if (rollback) set((s) => patchSession(s, sid, rollback, opts?.includeDetail));
    toastError(get, errorTitle, err);
  }
}

async function queueModelSave(
  get: () => AppState, set: SetState,
  opts: {
    selected: Partial<AppState>; patch: Partial<Omit<SessionSummary, "task_plan">>;
    rollbackSelected: Partial<AppState>; rollbackPatch: Partial<Omit<SessionSummary, "task_plan">>;
    save: (sid: string) => Promise<{ selected: Partial<AppState>; patch: Partial<Omit<SessionSummary, "task_plan">> }>;
    errorTitle: string;
  },
) {
  const sid = get().activeSessionId;
  if (!sid) { set(opts.selected); return; }
  if (openingSessions.has(sid) || admissions.has(sid)) return;
  const generation = sessionGeneration, authGen = authGeneration;
  const applyPatch = (sel: Partial<AppState>, p: Partial<Omit<SessionSummary, "task_plan">>, checkGen = false) =>
    set((s) => ({ ...((!checkGen || generation === sessionGeneration) && s.activeSessionId === sid ? sel : {}), ...patchSession(s, sid, p, true) }));
  applyPatch(opts.selected, opts.patch);
  const previous = modelSaves.get(sid);
  const promise = (async () => {
    await previous;
    if (authGen !== authGeneration || generation !== sessionGeneration) return;
    try {
      const resolved = await opts.save(sid);
      if (authGen !== authGeneration) return;
      applyPatch(resolved.selected, resolved.patch, true);
    } catch (err) {
      if (authGen === authGeneration) {
        applyPatch(opts.rollbackSelected, opts.rollbackPatch, true);
        toastError(get, opts.errorTitle, err, { sessionId: sid });
      }
    }
  })();
  modelSaves.set(sid, promise);
  await promise;
  if (modelSaves.get(sid) === promise) modelSaves.delete(sid);
}

export const useAppStore = create<AppState>((set, get) => ({
  booted: false, bootError: null,
  meta: null, slashCatalog: { commands: [] }, permissions: null,
  models: { models: [], all: [], default: "" }, agents: [],
  sessionsById: {}, sessionOrder: [], sessionsNextOffset: null, loadingMoreSessions: false,
  detailsById: {}, tracesBySession: {}, meterBySession: {}, uiCommandSeqBySession: {}, previewBySession: {}, runsById: {},
  activeSessionId: null, selectedModel: null, selectedReasoningEffort: null, selectedPersonaId: "main", harnessMode: initialHarnessMode(), executionMode: "auto",
  composerDrafts: restoredComposerDrafts(),
  notifications: [], workInbox: { attention: [], recent: [] }, artifactVersion: 0, liveVersion: 0, toasts: [],
  theme: initialTheme(), sidebarOpen: initialSidebarOpen(), sidebarWidth: initialSidebarWidth(),
  inspectorOpen: false, inspectorTab: "live", liveMode: "browser", ...RESET_SESSION_UI,
  inspectorWidth: 440, inspectorWidthManual: false, inspectorMode: "default", canvasFocusNonce: 0, loadingSessionId: null,
  lightboxImage: null, activeView: null, commandPaletteOpen: false, searchQuery: "",

  boot() {
    if (consumeLogoutCookie()) {
      set({ composerDrafts: {} });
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
        const restoringNewDraft = !sessionIdFromLocation() && Boolean(provisional?.text);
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
          } else if (ev.kind === "app_alert") {
            const d = ev.data ?? {};
            const title = typeof d.title === "string" ? d.title : "App alert";
            const app = typeof d.app_title === "string" ? d.app_title : "";
            const summary = typeof d.summary === "string" ? d.summary : undefined;
            get().pushToast({
              title: app ? `${app}: ${title}` : title,
              body: summary,
              tone: d.severity === "high" ? "error" : "info",
            });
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
            const d = get().detailsById[activeSessionId];
            attachSessionStream(activeSessionId, 0, set, get, generation, Boolean(d && !d.active && !d.active_turn));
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
        attachSessionStream(sessionId, get().runsById[sessionId]?.cursor ?? 0, set, get, generation, !detail.active && !detail.active_turn);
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
        set((s) => {
          chosenModel = selected ? s.selectedModel : null;
          chosenEffort = selected ? s.selectedReasoningEffort : null;
          const provisional = s.composerDrafts[""];
          const hasProvisional = Boolean(
            provisional && (
              provisional.text || provisional.attachments.length || provisional.uploads
              || provisional.submitting || provisional.sendError
            ),
          );
          let nextDrafts = s.composerDrafts;
          if (selected && (hasProvisional || carryPendingDraft) && provisional) {
            const { "": _drop, ...rest } = s.composerDrafts;
            nextDrafts = { ...rest, [sid]: provisional };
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
        persistComposerDrafts(get().composerDrafts);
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
    await patchSessionOptimistic(get, set, sessionId, { title: trimmed }, { title: get().sessionsById[sessionId]?.title }, "Could not rename thread", { includeDetail: true });
  },

  async togglePinSession(sessionId) {
    const cur = get().sessionsById[sessionId];
    if (!cur) return;
    const pinned = !cur.pinned;
    await patchSessionOptimistic(get, set, sessionId, { pinned }, { pinned: !pinned }, pinned ? "Could not pin thread" : "Could not unpin thread");
  },

  async deleteSession(sessionId, opts) {
    if (admissions.has(sessionId)) {
      get().pushToast({ title: "Could not delete thread", body: "Wait for the current request to finish first.", tone: "warning", sessionId });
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
    const prev = get().sessionsById[sessionId]?.archived;
    await patchSessionOptimistic(get, set, sessionId, { archived }, prev !== undefined ? { archived: prev } : undefined,
      archived ? "Could not archive thread" : "Could not restore thread", { successTitle: archived ? "Thread archived" : "Thread restored" });
  },

  importSession: (file) => openCreatedSession(get, () => api.importSession(file), "Thread imported", "Could not import thread"),

  async setSessionModel(model) {
    const prevModel = get().selectedModel, prevEffort = get().selectedReasoningEffort;
    const effectiveId = model || get().models.default || get().models.default_model || "";
    const supported = (get().models.all ?? []).find((m) => m.id === effectiveId)?.request_capabilities?.reasoning_efforts ?? [];
    const nextEffort = prevEffort && supported.includes(prevEffort) ? prevEffort : null;
    await queueModelSave(get, set, {
      selected: { selectedModel: model, selectedReasoningEffort: nextEffort },
      patch: { model_override: model, reasoning_effort: nextEffort },
      rollbackSelected: { selectedModel: prevModel, selectedReasoningEffort: prevEffort },
      rollbackPatch: { model_override: prevModel, reasoning_effort: prevEffort },
      save: async (sid) => {
        const { model_override, reasoning_effort } = await api.setSessionModel(sid, model);
        const eff = reasoning_effort !== undefined ? reasoning_effort : nextEffort;
        return { selected: { selectedModel: model_override, selectedReasoningEffort: eff }, patch: { model_override, reasoning_effort: eff } };
      },
      errorTitle: "Could not save model",
    });
  },

  async setSessionReasoningEffort(effort) {
    const normalized = effort || null, prevEffort = get().selectedReasoningEffort;
    await queueModelSave(get, set, {
      selected: { selectedReasoningEffort: normalized },
      patch: { reasoning_effort: normalized },
      rollbackSelected: { selectedReasoningEffort: prevEffort },
      rollbackPatch: { reasoning_effort: prevEffort },
      save: async (sid) => {
        const { reasoning_effort } = await api.setSessionReasoningEffort(sid, normalized);
        const eff = reasoning_effort !== undefined ? reasoning_effort : normalized;
        return { selected: { selectedReasoningEffort: eff }, patch: { reasoning_effort: eff } };
      },
      errorTitle: "Could not save reasoning effort",
    });
  },

  setHarnessMode: (harnessMode) => { writeStorage("kageha.harnessMode", harnessMode); set({ harnessMode }); },
  setSelectedPersona: (selectedPersonaId) => set({ selectedPersonaId }),

  async sendMessage(text, opts) {
    const message = text.trim();
    if ((!message && !opts?.attachments?.length) || (opts?.attachments?.length ?? 0) > 8) return false;
    const authGen = authGeneration;
    const selectedPersonaId = get().selectedPersonaId;
    let sessionId = get().activeSessionId;
    const isAlternateCaller = typeof opts?.textRevision !== "number";
    const hasDraftContent = (d?: ComposerDraft) => Boolean(d && (d.text || d.attachments.length || d.uploads));
    const checkDraftBlocked = (d: ComposerDraft | undefined, toastSid?: string): boolean => {
      if (d?.deleting) return true;
      if (isAlternateCaller && hasDraftContent(d)) {
        get().pushToast({ title: "Clear or send your current composer draft first", tone: "info", ...(toastSid ? { sessionId: toastSid } : {}) });
        return true;
      }
      return false;
    };
    if (opts?.sessionId && opts.sessionId !== sessionId) return false;
    if (!sessionId) {
      if (checkDraftBlocked(get().composerDrafts[""])) return false;
      sessionId = await get().createSession({ personaId: selectedPersonaId, carryComposerDraft: true });
      if (authGen !== authGeneration || !sessionId || get().activeSessionId !== sessionId) return false;
    }
    if (checkDraftBlocked(get().composerDrafts[sessionId], sessionId)) return false;
    const generation = sessionGeneration;
    const current = () => authGen === authGeneration && generation === sessionGeneration && get().activeSessionId === sessionId;
    const waiting = get().runsById[sessionId]?.status;
    if (openingSessions.has(sessionId) || admissions.has(sessionId) || waiting === "streaming" || waiting === "waiting_approval") return false;
    admissions.add(sessionId);
    const sid = sessionId;
    const prior = get().runsById[sid] ?? emptyRun(sid);

    try {
      while (modelSaves.has(sid)) await modelSaves.get(sid);
      if (!current()) return false;
      const postWaitDraft = get().composerDrafts[sid];
      if (checkDraftBlocked(postWaitDraft, sid)) return false;
      const status = get().runsById[sid]?.status;
      if (status === "streaming" || status === "waiting_approval") return false;

      const requestId = opts?.clientRequestId || makeClientRequestId();
      const seededFromCall = isAlternateCaller && !hasDraftContent(postWaitDraft);
      let lockedRevision = opts?.textRevision ?? postWaitDraft?.revision ?? 0;

      if (seededFromCall) {
        get().updateComposerDraft(sid, (d) => {
          if (hasDraftContent(d)) return d;
          lockedRevision = text !== d.text ? d.revision + 1 : d.revision;
          return { ...d, text, attachments: opts?.attachments ?? [], sendError: "" };
        });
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
            [sid]: { ...previous, ...EMPTY_LIVE_TURN, status: "streaming", turnId: null, activityLabel: "Starting…" },
          },
        };
      });
      const res = await api.startTurn({
        ...turnBasePayload(get, sid, message),
        ...(get().executionMode !== "auto" ? { execution_mode: get().executionMode } : {}),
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
        const asked = findApproval(previous, qid);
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
            [sid]: withApprovals({
              ...(s.runsById[sid] ?? emptyRun(sid)),
              turnId, cursor, answeredQuestions: [], browserHandoff: null, computerHandoff: null,
            }, []),
          },
        };
      });
      persistComposerDrafts(get().composerDrafts);
      if (current()) attachSessionStream(sid, cursor, set, get, generation);
      return true;
    } catch (err) {
      if (authGen !== authGeneration || (err instanceof ApiError && err.status === 401)) return false;
      const error = err instanceof Error ? err.message : "Failed to send message";
      const restoredRun: SessionRun = prior.status === "streaming" ? { ...prior, status: "idle" } : prior;
      set((s) => {
        const existing = s.composerDrafts[sid];
        const cur = existing ?? makeEmptyDraft();
        const shouldSeed = !existing && typeof opts?.textRevision !== "number";
        const seededText = shouldSeed ? text : cur.text;
        const nextDraft: ComposerDraft = {
          ...cur,
          text: seededText,
          revision: seededText !== cur.text ? cur.revision + 1 : cur.revision,
          attachments: shouldSeed ? (opts?.attachments ?? []) : cur.attachments,
          sendError: error,
        };
        const prevDetail = s.detailsById[sid];
        const nextDetailsById = prevDetail && prevDetail.messages.some((m) => m.id?.startsWith("optimistic-req-"))
          ? {
              ...s.detailsById,
              [sid]: { ...prevDetail, messages: prevDetail.messages.filter((m) => !m.id?.startsWith("optimistic-req-")) },
            }
          : s.detailsById;
        return {
          composerDrafts: { ...s.composerDrafts, [sid]: nextDraft },
          detailsById: nextDetailsById,
          runsById: { ...s.runsById, [sid]: restoredRun },
        };
      });
      persistComposerDrafts(get().composerDrafts);
      if (current()) attachSessionStream(sid, prior.cursor, set, get, generation);
      get().pushToast({ title: "Send failed", body: error, tone: "error", sessionId: sid });
      return false;
    } finally {
      admissions.delete(sid);
    }
  },

  async resumeTurn(sessionId, turnId, opts) {
    const authGen = authGeneration, generation = sessionGeneration;
    const current = () => authGen === authGeneration && generation === sessionGeneration && get().activeSessionId === sessionId;
    const status = get().runsById[sessionId]?.status;
    if (!current() || openingSessions.has(sessionId) || admissions.has(sessionId) || status === "streaming" || status === "waiting_approval") return false;
    admissions.add(sessionId);
    const prior = get().runsById[sessionId] ?? emptyRun(sessionId);
    const label = opts?.label?.trim() || "Continue from checkpoint";
    const srcPlan = opts?.taskPlan?.steps?.length ? opts.taskPlan : null;
    const carriedPlan: TaskPlan | null = srcPlan ? (() => {
      const steps = srcPlan.steps.map((s) => (s.status === "failed" ? { ...s, status: "in_progress" as const } : { ...s }));
      if (!steps.some((s) => s.status === "in_progress")) {
        const idx = steps.findIndex((s) => s.status === "pending");
        if (idx >= 0) steps[idx] = { ...steps[idx], status: "in_progress" };
      }
      const active = steps.find((s) => s.status === "in_progress");
      return {
        ...srcPlan, turn_id: undefined, revision: (srcPlan.revision ?? 0) + 1, steps, total: steps.length,
        done: steps.filter((s) => s.status === "done").length, focus: active ? `Resuming: ${active.label}` : srcPlan.focus, finished_ms: null,
      };
    })() : null;
    try {
      detachSessionStream();
      bumpEnvSyncEpoch(sessionId);
      set((s) => ({ runsById: { ...s.runsById, [sessionId]: {
        ...prior, ...EMPTY_LIVE_TURN, status: "streaming", turnId: null, startedAt: Date.now(),
        activityLabel: carriedPlan?.focus || "Resuming from checkpoint…", taskPlan: carriedPlan,
      } } }));
      const res = await api.startTurn({ ...turnBasePayload(get, sessionId, label), resume_turn_id: turnId });
      if (authGen !== authGeneration || !res.turn_id) return false;
      const cursor = res.after_sequence ?? prior.cursor, nextTurnId = res.turn_id;
      set((s) => {
        const cur = s.runsById[sessionId] ?? emptyRun(sessionId);
        return { runsById: { ...s.runsById, [sessionId]: withApprovals({
          ...cur, turnId: nextTurnId, cursor, answeredQuestions: [],
          taskPlan: cur.taskPlan ? { ...cur.taskPlan, turn_id: nextTurnId } : null,
        }, []) } };
      });
      if (current()) attachSessionStream(sessionId, cursor, set, get, generation);
      return true;
    } catch (err) {
      if (authGen !== authGeneration) return false;
      set((s) => ({ runsById: { ...s.runsById, [sessionId]: { ...prior, status: "idle" } } }));
      get().pushToast({ title: "Could not resume", body: err instanceof Error ? err.message : "Could not resume task", tone: "error", sessionId });
      if (current()) attachSessionStream(sessionId, prior.cursor, set, get, generation, true);
      return false;
    } finally { admissions.delete(sessionId); }
  },

  async steerMessage(text, opts) {
    const authGen = authGeneration;
    const sid = get().activeSessionId;
    const trimmed = text.trim();
    const attachments = opts?.attachments ?? [];
    if (!sid || (!trimmed && !attachments.length)) return;
    const turnId = get().runsById[sid]?.turnId ?? null;
    const clientMsgId = opts?.messageId || makeClientRequestId();
    set((s) => updateDetail(s, sid, (detail) => ({
      ...detail,
      messages: [...(detail.messages ?? []), {
        id: clientMsgId, message_id: clientMsgId, turn_id: turnId ?? undefined,
        role: "user", text: trimmed, ...(attachments.length ? { attachments } : {}), steering: "pending",
      }],
    })));
    try {
      const res = await api.steerTurn(sid, trimmed, turnId, clientMsgId, attachments);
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
        set((s) => updateDetail(s, sid, (detail) => ({ ...detail, messages: (detail.messages ?? []).filter((m) => m.id !== clientMsgId) })));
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
    if (sid && prevRun) set((s) => (s.runsById[sid] ? { runsById: { ...s.runsById, [sid]: resolveApproval(s.runsById[sid], approvalId) } } : {}));
    try {
      await api.decideApproval(approvalId, approved, scope, reason);
    } catch (err) {
      if (isStaleApiError(err)) {
        if (sid) set((s) => dismissApprovalInState(s, sid, approvalId));
        get().pushToast({ title: err.message || "This approval is no longer pending", tone: "info", sessionId: sid ?? undefined });
        return;
      }
      if (sid && prevRun) set((s) => ({ runsById: { ...s.runsById, [sid]: prevRun } }));
      throw err;
    }
  },

  async answerQuestion(sessionId, questionId, payload) {
    const authGen = authGeneration;
    let res;
    try { res = await api.answerQuestion(sessionId, questionId, payload); } catch (err) {
      if (authGen === authGeneration && isStaleApiError(err)) {
        set((s) => dismissApprovalInState(s, sessionId, questionId));
        if (payload.skip) return;
      }
      throw err;
    }
    if (authGen !== authGeneration) return;
    set((s) => {
      const run = s.runsById[sessionId] ?? emptyRun(sessionId);
      const asked = findApproval(run, questionId);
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
    writeStorage("kageha.theme", theme);
    set({ theme });
  },

  toggleTheme: () => get().setTheme(get().theme === "dark" ? "light" : "dark"),
  setSidebarOpen(sidebarOpen) { writeStorage("kageha.sidebarOpen", String(sidebarOpen)); set({ sidebarOpen }); },
  setSidebarWidth(width) { const sidebarWidth = clampSidebarWidth(width); writeStorage("kageha.sidebarWidth", String(sidebarWidth)); set({ sidebarWidth }); },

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
        ...(s.agentActiveSurface === stage ? { agentActiveSurface: null } : {}),
      };
    });
  },
  setInspectorWidth: (w) => set({ inspectorWidth: Math.max(340, Math.min(1600, Math.round(w))), inspectorWidthManual: true }),
  resetInspectorWidth: () => set({ inspectorWidth: 440, inspectorWidthManual: false, inspectorMode: "default" }),
  setInspectorMode: (inspectorMode) =>
    set(() => ({ inspectorMode, ...(inspectorMode === "wide" && collapseSidebar(1700) ? { sidebarOpen: false } : {}) })),

  applyUiCommand(command, turnId, live = false) {
    const { action, surface, path, line, block_id, panel_size, sidebar, message, tone } = command;
    const sessionId = get().activeSessionId;
    const { inspectorMode, inspectorWidth, inspectorWidthManual } = parsePanelSize(panel_size);
    const layout = {
      ...(inspectorMode ? { inspectorMode } : {}), ...(inspectorWidth ? { inspectorWidth } : {}),
      ...(inspectorWidthManual !== undefined ? { inspectorWidthManual } : {}), ...sidebarPatch(sidebar),
    };
    if (action === "toast") {
      set(layout);
      if (message) get().pushToast({ title: message, tone: tone ?? "info" });
    } else if (action === "close") {
      if (surface) get().closeStageTab(surface);
      set((s) => {
        lockSurface(s, turnId);
        return { ...layout, ...(!surface ? { inspectorOpen: false, agentActiveSurface: null } : {}) };
      });
    } else if (action === "layout") {
      set({ ...layout, ...(panel_size ? { inspectorOpen: true } : {}) });
    } else if (action === "open" || action === "focus") {
      const target = surface ?? (command.preview || command.preview_dir || command.preview_port ? "preview" : path ? "files" : block_id ? "canvas" : undefined);
      const echoSelector = !live ? null
        : target === "canvas" && block_id ? echoSel("data-block-id", block_id)
        : target === "files" && path ? echoSel("data-file-path", path)
        : target ? echoSel("data-surface", target) : null;
      set((s) => ({
        ...(target ? routeSurface(s, target, "agent", turnId) : { inspectorOpen: true }),
        ...(s.activeSessionId && command.preview ? { previewBySession: { ...s.previewBySession, [s.activeSessionId]: command.preview } } : {}),
        ...(target === "files" && path ? { selectedFilePath: path, selectedFileLine: line ?? null, artifactVersion: s.artifactVersion + 1 } : {}),
        ...(target === "canvas" && block_id ? { selectedCanvasCardId: block_id, canvasFocusNonce: s.canvasFocusNonce + 1 } : {}),
        ...(echoSelector ? { agentEcho: { selector: echoSelector, nonce: (s.agentEcho?.nonce ?? 0) + 1 } } : {}),
        ...(inspectorMode === "wide" && collapseSidebar(1700) ? { sidebarOpen: false } : {}),
        ...layout,
      }));
      if (sessionId && (target === "preview" || command.preview || command.preview_dir || command.preview_port)) {
        void get().loadSessionPreview(sessionId);
      }
    }
  },
  setSpatialArmed: (spatialArmed) => set({ spatialArmed }),
  setSpatialTargets: (targets) => set({ spatialTargets: targets.slice(0, 2), spatialArmed: false }),
  addSpatialTarget: (target) => set((s) => {
    const dedup = s.spatialTargets.filter((t) => t.selector !== target.selector);
    const next = [...dedup, target].slice(-2);
    return { spatialTargets: next, spatialArmed: next.length < 2 ? s.spatialArmed : false };
  }),
  removeSpatialTarget: (index) => {
    const removed = get().spatialTargets[index];
    set((s) => ({ spatialTargets: s.spatialTargets.filter((_, i) => i !== index) }));
    const attPath = removed?.kind === "desktop" && typeof removed.attachment?.path === "string" ? removed.attachment.path : undefined;
    const sid = get().activeSessionId;
    if (attPath && sid) {
      get().updateComposerDraft(sid, (d) => ({ ...d, attachments: d.attachments.filter((a) => a.path !== attPath) }));
    }
  },
  clearSpatial: () => set({ spatialArmed: false, spatialTargets: [] }),
  openFileInInspector: (path, line = null) => set((s) => ({ ...routeSurface(s, "files"), selectedFilePath: path, selectedFileLine: line })),
  openLightbox: (lightboxImage) => set({ lightboxImage }),
  closeLightbox: () => set({ lightboxImage: null }),
  setActiveView: (activeView) => set({ activeView }),
  setCommandPaletteOpen: (commandPaletteOpen) => set({ commandPaletteOpen }),
  setSearchQuery: (searchQuery) => set({ searchQuery }),
  setComposerDraft: (text) => get().updateComposerDraft(get().activeSessionId, (d) => ({ ...d, text: text ?? "", sendError: "" })),
  updateComposerDraft(sessionId, update) {
    const key = sessionId ?? "";
    set((s) => {
      const prev = s.composerDrafts[key] ?? makeEmptyDraft();
      const updated = update(prev);
      const revision = updated.text !== prev.text ? prev.revision + 1 : updated.revision;
      const next: ComposerDraft = { ...updated, owner: updated.owner || prev.owner || nextDraftOwner(), revision };
      const isEmpty = !next.text && !next.attachments.length && !next.uploads && !next.submitting && !next.sendError && !next.deleting;
      return {
        composerDrafts: isEmpty ? withoutEntry(s.composerDrafts, key) : { ...s.composerDrafts, [key]: next },
      };
    });
    persistComposerDrafts(get().composerDrafts);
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
  useAppStore.setState({ composerDrafts: {}, loadingSessionId: null, spatialArmed: false, spatialTargets: [], agentEcho: null });
}

if (typeof window !== "undefined") {
  window.addEventListener("kageha-auth-changed", invalidateAuthState);
}
