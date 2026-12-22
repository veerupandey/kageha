import { clearComposerRecovery } from "./composerDraftStorage";
import type {
  AgentPersona, AnsweredQuestionGroup, Attachment, BootstrapResponse, CanvasBoard, CanvasCard, CanvasHistory, CanvasPlacement, EventTriggerItem, ModelTestResult, ModelsCatalog,
  NotificationItem, PermissionsState, RemoteHost, RemoteState, RemoteTestReport, SessionDetail, SessionEnvironmentState,
  SessionFileEntry, SessionPreview, SessionSummary, WorkInboxSnapshot, WorkSurface,
} from "./types";

export class ApiError extends Error {
  readonly status: number;
  readonly admission?: string;
  constructor(status: number, message: string, admission?: string) {
    super(message);
    this.status = status;
    this.admission = admission;
  }
}

const toAttachmentPaths = (attachments?: Attachment[]): string[] =>
  (attachments ?? []).map((a) => (typeof a === "string" ? a : a.path)).filter((p): p is string => typeof p === "string" && p.length > 0);

async function request<T>(path: string, init?: RequestInit): Promise<T> {
  const headers = new Headers(init?.headers);
  if (init?.body && !(init.body instanceof FormData) && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }
  const res = await fetch(path, { credentials: "same-origin", ...init, headers });
  if (res.status === 401) {
    clearComposerRecovery();
    if (typeof window !== "undefined") {
      window.dispatchEvent(new Event("kageha-auth-changed"));
      if (!window.location.pathname.startsWith("/login")) {
        window.location.assign(`/login?next=${encodeURIComponent(window.location.pathname + window.location.search)}`);
      }
    }
    throw new ApiError(401, "Authentication required");
  }
  if (res.status === 204) return undefined as T;
  const contentType = res.headers.get("content-type") || "";
  if (!res.ok) {
    let message = `Request failed (${res.status})`;
    let admission: string | undefined;
    if (contentType.includes("application/json")) {
      const data = (await res.json().catch(() => ({}))) as { error?: string; detail?: string; admission?: string };
      message = data.error || data.detail || message;
      if (typeof data.admission === "string") admission = data.admission;
    } else {
      const text = await res.text().catch(() => "");
      if (text) message = text.slice(0, 240);
    }
    throw new ApiError(res.status, message, admission);
  }
  return contentType.includes("application/json")
    ? ((await res.json()) as T)
    : ((await res.text()) as unknown as T);
}

type SessionCreated = Omit<SessionDetail, "updated_at">;
type SessionPatched = Pick<SessionSummary, "session_id" | "title" | "pinned" | "archived" | "lifecycle_status">;

const enc = encodeURIComponent;
const sp = (id: string, tail = "") => `/api/sessions/${enc(id)}${tail}`;
const send = <T>(path: string, method: string, body?: unknown, headers?: HeadersInit) =>
  request<T>(path, {
    method,
    ...(headers ? { headers } : {}),
    ...(body !== undefined ? { body: body instanceof FormData ? body : JSON.stringify(body) } : {}),
  });
const post = <T>(path: string, body?: unknown, headers?: HeadersInit) => send<T>(path, "POST", body, headers);
const del = <T>(path: string) => request<T>(path, { method: "DELETE" });
const triggersChanged = <T>(res: T): T => {
  if (typeof window !== "undefined") window.dispatchEvent(new Event("kageha:triggers-changed"));
  return res;
};
const compHeaders = (provider?: string): HeadersInit | undefined =>
  provider ? { "X-Kageha-Computer": provider } : undefined;

const INTEGRATION_PROVIDERS = [
  { id: "gmail", name: "Gmail" },
  { id: "google-calendar", name: "Google Calendar" },
  { id: "google-drive", name: "Google Drive" },
  { id: "github", name: "GitHub" },
] as const;

export function makeClientRequestId(prefix = "req"): string {
  if (typeof crypto !== "undefined" && typeof crypto.randomUUID === "function") {
    return `${prefix}_${crypto.randomUUID().replace(/-/g, "")}`;
  }
  return `${prefix}_${Date.now()}_${Math.random().toString(36).slice(2, 10)}`;
}

export const api = {
  // Single-roundtrip bootstrap
  bootstrap(sessionId?: string | null, limit = 60, signal?: AbortSignal) {
    const qs = new URLSearchParams({ limit: String(limit) });
    if (sessionId) qs.set("session_id", sessionId);
    return request<BootstrapResponse>(`/api/bootstrap?${qs}`, { signal });
  },

  // Sessions
  listSessions: (limit = 60, offset = 0) =>
    request<{ sessions: SessionSummary[]; next_offset?: number | null }>(`/api/sessions?limit=${limit}&offset=${offset}`),
  getSession: (sessionId: string, signal?: AbortSignal) => request<SessionDetail>(sp(sessionId), { signal }),
  getSessionEvents: (sessionId: string, after = 0, limit = 500, signal?: AbortSignal) =>
    request<{ events?: Array<Record<string, unknown>>; has_more?: boolean; next_after?: number }>(
      sp(sessionId, `/events?after=${after}&limit=${limit}`),
      { signal },
    ),
  createSession: (body: { persona_id?: string; project?: string | null } = {}) => post<SessionCreated>("/api/sessions", body),
  updateSession: (sessionId: string, patch: { title?: string; pinned?: boolean; archived?: boolean }) =>
    send<SessionPatched>(sp(sessionId), "PATCH", patch),
  deleteSession: (sessionId: string) => del<{ ok: boolean }>(sp(sessionId)),
  setSessionModel: (sessionId: string, model: string | null, reasoningEffort?: string | null) =>
    post<{ model_override: string | null; reasoning_effort?: string | null }>(
      sp(sessionId, "/model"),
      reasoningEffort !== undefined ? { model, reasoning_effort: reasoningEffort } : { model },
    ),
  setSessionReasoningEffort: (sessionId: string, reasoningEffort: string | null) =>
    post<{ model_override: string | null; reasoning_effort?: string | null }>(
      sp(sessionId, "/model"),
      { reasoning_effort: reasoningEffort },
    ),

  // Chat turn control
  startTurn(payload: {
    session_id: string; message: string; model?: string | null; reasoning_effort?: string | null;
    execution_mode?: "auto" | "standard" | "persistent"; stop_at_ms?: number;
    harness_mode?: "auto" | "freehand";
    persona_id?: string | null; attachments?: Attachment[]; mode?: string | null; client_request_id?: string;
    resume_turn_id?: string;
  }) {
    const attachmentPaths = toAttachmentPaths(payload.attachments);
    return post<{
      event_stream?: string; session_id?: string; turn_id?: string; after_sequence?: number;
      ok?: boolean; answered_question?: string; resumed_live?: boolean;
      summary?: AnsweredQuestionGroup | null;
    }>("/api/chat/stream", {
      session_id: payload.session_id,
      client_request_id: payload.client_request_id || makeClientRequestId(),
      message: payload.message,
      ...(payload.resume_turn_id ? { resume_turn_id: payload.resume_turn_id } : {}),
      model: payload.model || undefined,
      ...(payload.reasoning_effort ? { reasoning_effort: payload.reasoning_effort } : {}),
      ...(payload.harness_mode && payload.harness_mode !== "auto" ? { harness_mode: payload.harness_mode } : {}),
      persona_id: payload.persona_id || undefined,
      agent_id: payload.persona_id || undefined,
      recipient_id: payload.persona_id || undefined,
      ...(payload.execution_mode ? {execution_mode:payload.execution_mode} : {}),
      ...(payload.stop_at_ms ? {stop_at_ms:payload.stop_at_ms} : {}),
      agent_mode: payload.mode || undefined,
      ...(attachmentPaths.length > 0 ? { attachments: attachmentPaths } : {}),
      event_stream: "session",
    });
  },
  steerTurn: (sessionId: string, message: string, turnId?: string | null, messageId?: string, attachments?: Attachment[]) => {
    const attachmentPaths = toAttachmentPaths(attachments);
    return post<{ ok: boolean; message_id?: string }>("/api/chat/steer", {
      session_id: sessionId, message, turn_id: turnId || undefined, message_id: messageId || undefined,
      ...(attachmentPaths.length > 0 ? { attachments: attachmentPaths } : {}),
    });
  },
  cancelTurn: (sessionId: string, turnId?: string | null) =>
    post<{ ok: boolean }>("/api/chat/cancel", { session_id: sessionId, turn_id: turnId || undefined }),
  uploadFile(sessionId: string, file: File): Promise<Attachment> {
    const form = new FormData();
    form.append("file", file);
    return post<Attachment & { bytes?: number }>(sp(sessionId, "/upload"), form)
      .then(({ bytes, ...attachment }) => ({ ...attachment, size: attachment.size ?? bytes }));
  },

  // Approvals & Permissions
  decideApproval: (approvalId: string, approved: boolean, scope: "once" | "session" | "full" = "once", reason?: string) =>
    post<{ ok: boolean }>("/api/approvals", { approval_id: approvalId, approved, scope, reason: reason || undefined }),
  answerQuestion: (
    sessionId: string,
    questionId: string,
    payload: { answer?: string; custom_answer?: string; custom?: boolean; answers?: Record<string, unknown>; skip?: boolean },
  ) => post<{ ok: boolean; resumed_live?: boolean; turn_id?: string; summary?: AnsweredQuestionGroup | null }>(sp(sessionId, `/questions/${enc(questionId)}`), payload),
  holdQuestion: (sessionId: string, questionId: string) =>
    post<{ ok: boolean; held?: boolean; question_id?: string }>(sp(sessionId, `/questions/${enc(questionId)}`), { hold: true }),
  getPermissions: (sessionId?: string | null) =>
    request<PermissionsState>(sessionId ? `/api/permissions?session_id=${enc(sessionId)}` : "/api/permissions"),
  setPermissions: (body: { mode?: string; profile?: string; session_id?: string; confirm_full?: boolean }) =>
    post<PermissionsState>("/api/permissions", body),
  controlWorker: (id: string, action: "message" | "cancel" | "resume", body: Record<string, unknown>) =>
    post<{ ok: boolean }>(`/api/jobs/${enc(id)}/${action}`, body),

  // Files, Canvas & Tool Details
  async listSessionFiles(sessionId: string): Promise<{ files: SessionFileEntry[] }> {
    type Raw = SessionFileEntry & { content_type?: string };
    const res = await request<{ artifacts?: Raw[]; files?: Raw[]; items?: Raw[] }>(sp(sessionId, "/artifacts"));
    return {
      files: (res.artifacts ?? res.files ?? res.items ?? []).map((entry) => ({
        ...entry,
        mime: entry.mime || entry.content_type,
        name: entry.name || entry.path.split("/").pop() || entry.path,
      })),
    };
  },
  listProjectFiles: (q = "", limit = 40) =>
    request<{ files: SessionFileEntry[]; project_root?: string }>(`/api/project/files?${new URLSearchParams({ q, limit: String(limit) })}`),
  getSessionCanvas: (sessionId: string) =>
    request<{ canvas_cards: CanvasBoard | CanvasCard[] | null; branch?: string; inline_widgets?: Record<string, CanvasBoard> | null }>(sp(sessionId, "/canvas")),
  updateCanvasLayout: (
    sessionId: string,
    payload: {
      branch?: string;
      expectedVersion: number;
      layout?: CanvasBoard["layout"];
      changes?: Array<{ id: string; placement?: CanvasPlacement | null; size?: string; priority?: number }>;
    },
  ) => post<{ ok: boolean; version: number; branch: string; changed: string[]; board: CanvasBoard }>(sp(sessionId, "/canvas/layout"), payload),
  getSessionPreview: (sessionId: string) => request<{ preview: SessionPreview | null }>(sp(sessionId, "/preview")),
  openSessionPreview: (sessionId: string, body: { dir_path?: string; port?: number; job_id?: string; title?: string }) =>
    post<{ preview: SessionPreview }>(sp(sessionId, "/preview"), body),
  closeSessionPreview: (sessionId: string, stopJob = false) =>
    del<{ ok: boolean; stopped_job?: boolean }>(sp(sessionId, `/preview${stopJob ? "?stop_job=1" : ""}`)),
  postCanvasAction: (
    sessionId: string,
    payload: { blockId: string; actionId: string; version: number; payload?: unknown; turnId?: string },
  ) => post<{ ok?: boolean; message?: string; queued?: boolean }>(sp(sessionId, "/canvas/action"), payload),
  saveCanvasState: (
    sessionId: string,
    payload: { blockId: string; state: unknown; turnId?: string; expectedVersion?: number },
  ) => post<{ ok: boolean; blockId?: string }>(sp(sessionId, "/canvas/state"), payload),
  saveSurfaceState: (
    surfaceId: string,
    payload: { blockId: string; state: unknown; expectedVersion?: number },
  ) => post<{ ok: boolean; blockId?: string }>(`/api/surfaces/${enc(surfaceId)}/state`, payload),
  promoteInlineWidget: (
    sessionId: string,
    payload: { turnId: string; blockId: string },
  ) => post<{ ok: boolean; applied?: boolean; version?: number; promotedBlockId?: string; rejected?: { id: string; reason: string }[] }>(sp(sessionId, "/canvas/promote"), payload),
  getCanvasBindings: (sessionId: string, blockId: string, turnId?: string, signal?: AbortSignal) => {
    const q = new URLSearchParams({ blockId, ...(turnId ? { turnId } : {}) });
    return request<{ ok: boolean; data: Record<string, unknown>; errors?: Record<string, string>; updated_at?: number }>(
      sp(sessionId, `/canvas/bindings?${q}`),
      signal ? { signal } : undefined,
    );
  },
  getSurfaceBindings: (surfaceId: string, blockId: string, signal?: AbortSignal) => {
    const q = new URLSearchParams({ blockId });
    return request<{ ok: boolean; data: Record<string, unknown>; errors?: Record<string, string>; updated_at?: number }>(
      `/api/surfaces/${enc(surfaceId)}/bindings?${q}`,
      signal ? { signal } : undefined,
    );
  },
  getToolDetails: (sessionId: string, attemptId: string) =>
    request<{ arguments?: unknown; result?: string; error?: string; truncated?: boolean }>(sp(sessionId, `/tool-attempts/${enc(attemptId)}`)),

  // Live Browser / Computer / Linux Desktop / Session State
  getSessionState: (sessionId: string) => request<SessionEnvironmentState>(sp(sessionId, "/state")),
  browserCommand: (sessionId: string, action: string, body: Record<string, unknown> = {}) =>
    post<Record<string, unknown>>(sp(sessionId, `/browser/${action}`), body),
  getComputerState: (sessionId: string, providerHeader?: string) =>
    request<Record<string, unknown>>(sp(sessionId, "/computer/state"), { headers: compHeaders(providerHeader) }),
  getComputerPreview: (sessionId: string, providerHeader?: string) =>
    request<Record<string, unknown>>(sp(sessionId, "/computer/preview"), { headers: compHeaders(providerHeader) }),
  computerOp: (sessionId: string, op: string, body: Record<string, unknown> = {}, providerHeader?: string) =>
    post<Record<string, unknown>>(sp(sessionId, `/computer/${op}`), body, compHeaders(providerHeader)),
  getOverlay: (sessionId: string) => request<Record<string, unknown>>(sp(sessionId, "/overlay")),
  clearOverlay: (sessionId: string) => post<Record<string, unknown>>(sp(sessionId, "/overlay/clear"), {}),
  captureDesktopPoint: (sessionId: string, body: { cancel?: boolean } = {}) =>
    post<{
      ok: boolean;
      cancelled?: boolean;
      timed_out?: boolean;
      capture?: {
        id: string;
        window_id: number;
        app: string;
        title: string;
        rect: [number, number, number, number];
        attachment?: Record<string, unknown> | null;
        preview_url?: string | null;
      };
    }>(sp(sessionId, "/overlay/capture"), body),
  machineCommand: (sessionId: string, command: string) => post<Record<string, unknown>>("/api/machine", { session_id: sessionId, command }),

  // Models, Settings, MCP, Integrations, Channels, Skills, Plugins, Hooks
  getModels: () => request<ModelsCatalog>("/api/models"),
  getProviderSetup: () => request<Record<string, unknown>>("/api/provider-setup"),
  saveProviderSetup: (path: string, method: "POST" | "PUT" | "PATCH" | "DELETE", body?: unknown) =>
    send<Record<string, unknown>>(path, method, body),
  testModel: (modelId: string, opts?: { makeDefault?: boolean; detailed?: boolean }) =>
    post<ModelTestResult>("/api/provider-setup/test", {
      model_id: modelId, make_default: opts?.makeDefault === true, detailed: opts?.detailed !== false,
    }),
  testProviders: (modelIds?: string[]) =>
    post<{ ok: boolean; results: ModelTestResult[] }>("/api/provider-setup/test-providers", modelIds ? { model_ids: modelIds } : {}),
  createConnection: (body: { provider: string; label?: string; api_key?: string }) =>
    post<{ ok: boolean; id: string }>("/api/provider-setup/connections", body),
  deleteConnection: (id: string) => del<{ ok: boolean; id: string }>(`/api/provider-setup/connections/${enc(id)}`),
  codexConnectionLogin: (id: string) =>
    post<{ ok: boolean; authorization_url?: string }>(`/api/provider-setup/connections/${enc(id)}/codex/login`, {}),
  codexConnectionRefresh: (id: string) =>
    post<Record<string, unknown>>(`/api/provider-setup/connections/${enc(id)}/codex/refresh`, {}),
  getMcpServers: () => request<Record<string, unknown>>("/api/mcp"),
  async getIntegrations(): Promise<Record<string, unknown>> {
    const settled = await Promise.allSettled(
      INTEGRATION_PROVIDERS.map(async (p): Promise<Record<string, unknown>> => {
        const data = await request<Record<string, unknown>>(`/api/integrations/${p.id}`);
        return {
          ...data,
          id: p.id,
          name: p.name,
          account_email: data.email || data.account_email || data.account_id,
          error: data.authorization_error || data.error,
        };
      }),
    );
    const integrations: Record<string, unknown>[] = [];
    let firstError: unknown = null;
    for (const r of settled) {
      if (r.status === "fulfilled") integrations.push(r.value);
      else if (!firstError) firstError = r.reason;
    }
    if (integrations.length === 0 && firstError) {
      throw firstError instanceof Error ? firstError : new Error("Could not load integrations");
    }
    return { integrations };
  },
  getChannels: () => request<Record<string, unknown>>("/api/channels"),
  getSkills: () => request<Record<string, unknown>>("/api/extensions/skills"),
  getPlugins: () => request<Record<string, unknown>>("/api/plugins"),
  getPluginCatalog: () => request<Record<string, unknown>>("/api/plugins/catalog"),
  getHooks: () => request<Record<string, unknown>>("/api/hooks"),
  getAgents: () => request<{ agents: AgentPersona[] }>("/api/agents"),

  // Session lifecycle & portability
  forkSession: (id: string) => post<{ session_id: string; unavailable_attachments?: number }>(sp(id, "/fork")),
  exportSessionUrl: (id: string) => sp(id, "/export"),
  importSession: (file: File) =>
    request<{ session_id: string }>("/api/sessions/import", { method: "POST", headers: { "Content-Type": "application/zip" }, body: file }),
  closeSession: (id: string) => post<Record<string, unknown>>(sp(id, "/close")),

  // Schedules, Notifications, Inbox
  getSchedules: () => request<Record<string, unknown>>("/api/schedules"),
  mutateSchedule: (method: "POST", body: Record<string, unknown>) =>
    send<Record<string, unknown>>("/api/schedules", method, body),
  getNotifications: () => request<{ notifications: NotificationItem[] }>("/api/notifications"),
  markNotificationRead: (id: string) => post<{ ok: boolean }>(`/api/notifications/${enc(id)}/read`),
  snoozeNotification: (id: string, minutes = 30) => post<{ ok: boolean }>(`/api/notifications/${enc(id)}/snooze`, { minutes }),
  getWorkInbox: () => request<WorkInboxSnapshot>("/api/work-inbox"),

  // Knowledge Bases & Peers
  getKnowledgeBases: () => request<Record<string, unknown>>("/api/knowledge-bases"),
  searchKnowledgeBase: (id: string, q: string) =>
    request<{ items?: Array<{ source?: string; text?: string; citation?: string; score?: number }> }>(
      `/api/knowledge-bases/${enc(id)}/search?${new URLSearchParams({ q })}`,
    ),
  getKnowledgeSource: (id: string, name: string) =>
    request<{ filename: string; content: string; sha256?: string; revision?: number; editable?: boolean }>(
      `/api/knowledge-bases/${enc(id)}/sources/${enc(name)}`,
    ),
  saveKnowledgeSource: (id: string, name: string, content: string, expectedRevision?: number) =>
    send<{ filename: string; content: string; revision?: number }>(
      `/api/knowledge-bases/${enc(id)}/sources/${enc(name)}`,
      "PUT",
      { content, ...(typeof expectedRevision === "number" ? { expected_revision: expectedRevision } : {}) },
    ),
  mutateKnowledgeBase: (path: string, method: "POST" | "PUT" | "DELETE", body?: unknown) =>
    send<Record<string, unknown>>(path, method, body),

  // Agent Continuity Memory
  getContinuityMemory: (chatId?: string | null) =>
    request<{ ok: boolean; global_memory: string; session_memory: string; archives: string[]; max_bytes?: number }>(
      chatId ? `/api/continuity/memory?${new URLSearchParams({ chat_id: chatId })}` : "/api/continuity/memory",
    ),
  saveContinuityMemory: (payload: { scope: "global" | "session"; chat_id?: string | null; content: string }) =>
    send<{ ok: boolean; global_memory: string; session_memory: string; archives: string[]; max_bytes?: number }>(
      "/api/continuity/memory",
      "PUT",
      payload,
    ),
  consolidateContinuityMemory: (chatId?: string | null) =>
    post<{ ok: boolean; busy?: boolean; trigger?: string; consolidated?: Array<Record<string, unknown>> }>(
      "/api/continuity/consolidate",
      chatId ? { chat_id: chatId } : {},
    ),

  // Remote SSH Linux VMs
  getRemote: (sessionId?: string | null) =>
    request<RemoteState>(sessionId ? `/api/remote?${new URLSearchParams({ session_id: sessionId })}` : "/api/remote"),
  saveRemoteHost: (host: Partial<RemoteHost>) => post<RemoteState>("/api/remote/hosts", host),
  deleteRemoteHost: (id: string) => del<RemoteState>(`/api/remote/hosts/${enc(id)}`),
  scanRemoteHostKey: (host: string, port = 22) =>
    post<{ ok: boolean; host_public_key: string; host_fingerprint: string }>("/api/remote/scan-key", { host, port }),
  testRemoteHost: (body: { host_id: string } | Partial<RemoteHost>) =>
    post<{ ok: boolean; report: RemoteTestReport }>("/api/remote/test", body),
  activateRemoteHost: (sessionId: string, active: boolean, hostId = "") =>
    post<{ ok: boolean; session_id: string; active: boolean; host_id: string; cleanup_warning?: string }>(
      "/api/remote/activate",
      { session_id: sessionId, active, host_id: hostId },
    ),

  // Work Surfaces (Living Desk & actionable boards)
  getSurface: (id: string) => request<WorkSurface>(`/api/surfaces/${enc(id)}`),
  postSurfaceAction: (id: string, body: { revision: number; block_id?: string; action_id: string; request_id: string; payload?: unknown; compact?: boolean }) =>
    post<{ ok: boolean; idempotent?: boolean; instant?: boolean; elapsed_ms?: number; data?: unknown; app_state?: unknown; state: string; receipt?: Record<string, unknown>; bindings?: { data: Record<string, unknown>; errors?: Record<string, string> }; surface?: WorkSurface }>(`/api/surfaces/${enc(id)}/actions`, body),
  projectSurface: (id: string, body: { window_id?: number } = {}) =>
    post<{ ok: boolean; projectionId: string; surfaceId: string; revision: number }>(`/api/surfaces/${enc(id)}/project`, body),
  pinCanvasAsApp: (body: { session_id: string; title?: string; cadence?: string; revision?: number }) =>
    post<{ ok: boolean; surface: WorkSurface }>("/api/surfaces/pin-canvas", body),
  refreshSurface: (id: string, body: { instruction?: string } = {}) =>
    post<{ ok: boolean; run?: { session_id?: string; request_id?: string; turn_id?: string }; surface: WorkSurface }>(`/api/surfaces/${enc(id)}/refresh`, body),
  recall: (q: string, limit = 10, signal?: AbortSignal) =>
    request<{
      ok: boolean;
      query: string;
      items: Array<{
        kind: "knowledge" | "app" | "canvas" | "session";
        id: string;
        title: string;
        snippet?: string;
        meta?: string;
        session_id?: string;
        kb_id?: string;
        source?: string;
        surface_id?: string;
      }>;
    }>(`/api/recall?${new URLSearchParams({ q, limit: String(limit) })}`, signal ? { signal } : undefined),
  archiveSurface: (id: string) =>
    del<{ ok: boolean; id: string; state: string }>(`/api/surfaces/${enc(id)}`),
  listTriggers: (surfaceId?: string) =>
    request<{ ok: boolean; items: EventTriggerItem[] }>(
      surfaceId ? `/api/triggers?${new URLSearchParams({ surface_id: surfaceId })}` : "/api/triggers",
    ),
  createTrigger: (body: {
    name: string;
    kind: "kb_change" | "file_change" | "app_alert";
    target: string;
    instruction: string;
    cooldown_secs?: number;
    block_id?: string;
    action_id?: string;
    cadence_secs?: number;
    skill_name?: string;
    notify?: Array<"inbox" | "telegram">;
  }) => post<{ ok: boolean; id: string }>("/api/triggers", body).then(triggersChanged),
  toggleTrigger: (id: string, enabled: boolean) =>
    post<{ ok: boolean; id: string; enabled: boolean }>(`/api/triggers/${enc(id)}/toggle`, { enabled }).then(triggersChanged),
  deleteTrigger: (id: string) => del<{ ok: boolean; id: string }>(`/api/triggers/${enc(id)}`).then(triggersChanged),
  getCanvasHistory: (sessionId: string) => request<CanvasHistory>(sp(sessionId, "/canvas/history")),
  getCanvasRevision: (sessionId: string, revision: number) =>
    request<{ revision: number; branchId: string; board: CanvasBoard; createdAt: number }>(sp(sessionId, `/canvas/revisions/${revision}`)),
  branchCanvas: (sessionId: string, body: { name: string; from_revision?: number; switch?: boolean }) =>
    post<{ ok: boolean; branch: string; version: number; board: CanvasBoard }>(sp(sessionId, "/canvas/branch"), body),
  restoreCanvas: (sessionId: string, body: { revision?: number; branch?: string; promote?: boolean }) =>
    post<{ ok: boolean; version: number; branch: string; board: CanvasBoard }>(sp(sessionId, "/canvas/restore"), body),

  // Generic helper for dynamic sub-endpoints inside lazy views
  json: request,
};
