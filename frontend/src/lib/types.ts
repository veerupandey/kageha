export type ThemeMode = "dark" | "light";
export type InspectorTab = "preview" | "live" | "files" | "canvas" | "subagents";
export type InspectorMode = "default" | "wide" | "fullscreen";
export type LiveMode = "browser" | "computer" | "docker";
export type AgentSurface = "preview" | "browser" | "computer" | "docker" | "files" | "canvas" | "subagents";
export type StageTabId = AgentSurface;
export type SecondaryView = "settings" | "schedules" | "knowledge" | null;

export interface SessionPreview {
  token: string;
  mode: "static" | "proxy" | string;
  title?: string | null;
  dir_path?: string | null;
  port?: number | null;
  job_id?: string | null;
  url: string;
  updated_at?: number;
}

export interface SessionEnvironmentState {
  live_surface?: string | null;
  selected_target?: string | null;
  browser_target?: Record<string, unknown> | null;
  open_handoffs?: Array<Record<string, unknown>>;
  selected_destination?: {
    id?: string;
    label?: string;
    capabilities?: {
      browser?: boolean;
      desktop?: boolean;
      files?: boolean;
      jobs?: boolean;
      shell?: boolean;
    };
  } | null;
}

export interface MetaInfo {
  brand: string;
  runtime: string;
  project_root?: string;
  features?: Record<string, boolean>;
}

interface SlashCommand {
  id: string;
  label: string;
  kind?: string;
  description?: string;
}

interface Capabilities {
  browser?: boolean;
  computer?: boolean;
  machine?: boolean;
  models?: boolean;
}

export interface SlashCatalog {
  commands: SlashCommand[];
  capabilities?: Capabilities;
}

export interface PermissionsState {
  ok?: boolean;
  mode: string;
  scope: string;
  profile: string;
  auto_approve: boolean;
  session_id?: string | null;
  reviewer_available?: boolean;
  legacy_routine?: boolean;
}

export interface ModelHealth {
  status:
    | "ok"
    | "auth_error"
    | "rate_limited"
    | "billing_error"
    | "config_error"
    | "timeout"
    | "unavailable"
    | string;
  http_status?: number | null;
  latency_ms?: number | null;
  detail?: string | null;
  checked_at?: number | null;
}

export interface ModelEntry {
  id: string;
  provider?: string;
  model?: string;
  display_name?: string;
  protocol?: string;
  family?: string;
  connection_id?: string | null;
  connection_label?: string | null;
  connection_issue?: string | null;
  health?: ModelHealth | null;
  ready?: boolean;
  supported?: boolean;
  vision?: boolean;
  capabilities?: string[];
  request_capabilities?: {
    reasoning_efforts?: string[];
  } | null;
  context_window?: number;
  default_harness?: string;
}

export interface ModelTestResult {
  ok: boolean;
  model_id: string;
  provider?: string;
  protocol?: string;
  connection_id?: string | null;
  connection_label?: string | null;
  display_name?: string;
  status: string;
  http_status?: number | null;
  latency_ms?: number | null;
  message?: string;
  error?: string;
  raw_detail?: string;
}

export interface NamedConnection {
  id: string;
  provider: string;
  label: string;
  custom_label?: string;
  ready?: boolean;
  model_count?: number;
  codex?: {
    state?: string;
    model_ids?: string[];
    login_state?: Record<string, unknown> | null;
  };
}

export interface ModelsCatalog {
  models: string[];
  all: ModelEntry[];
  default: string;
  default_model?: string;
  credentials_locked?: boolean;
}

export interface AgentPersona {
  id: string;
  name: string;
  description?: string;
  avatar?: string;
  builtin?: boolean;
  system_prompt?: string;
  pinned_skills?: string[];
}

interface TeamEntry {
  id: string;
  name: string;
  description?: string;
  members?: string[];
}

interface ProjectEntry {
  id: string;
  name: string;
  description?: string;
  color?: string;
}

export interface Attachment {
  id?: string;
  name?: string;
  filename?: string;
  path?: string;
  mime?: string;
  content_type?: string;
  size?: number;
  url?: string;
  kind?: string;
}

export interface ToolCall {
  id: string;
  name: string;
  status: "pending" | "running" | "done" | "failed" | "blocked" | "denied" | "unconfirmed" | string;
  args_preview?: string;
  result_preview?: string;
  error_preview?: string;
  started_at?: number;
  finished_at?: number;
  duration_ms?: number;
  diff?: string;
  attempt_id?: string;
  subagent_graph?: WorkerJob[];
}

interface QuestionFieldOption {
  value: string;
  label: string;
}

export interface QuestionField {
  id: string;
  type: "text" | "textarea" | "radio" | "checkbox" | "select" | "confirm";
  label: string;
  placeholder?: string;
  required?: boolean;
  options?: QuestionFieldOption[];
}

export interface AnsweredQuestionItem {
  question: string;
  answer: string | null;
  write_in?: boolean;
  skipped?: boolean;
}

export interface AnsweredQuestionGroup {
  id: string;
  turn_id?: string;
  items: AnsweredQuestionItem[];
}

interface TaskPlanStep {
  id: string;
  label: string;
  status: "pending" | "in_progress" | "done" | "skipped" | "failed";
}

export interface TaskPlan {
  turn_id?: string;
  revision: number;
  steps: TaskPlanStep[];
  done: number;
  total: number;
  focus?: string | null;
  started_ms?: number;
  updated_ms?: number;
  finished_ms?: number | null;
}

export interface ApprovalRequest {
  approval_id: string;
  turn_id?: string;
  session_id?: string;
  action: string;
  detail: string;
  question?: string;
  tool?: string;
  summary?: string;
  risk?: string;
  risk_class?: string;
  options?: string[];
  fields?: QuestionField[];
  nonblocking?: boolean;
  allow_custom?: boolean;
  context?: Record<string, unknown>;
}

export interface WorkerJob {
  id: string;
  name?: string;
  title?: string;
  agent_id?: string;
  parent_chat?: string;
  parent_job_id?: string;
  revision?: number;
  run_id?: string;
  controls?: { steer?: boolean; cancel?: boolean; resume?: boolean };
  progress?: {
    label?: string;
    turn_id?: string;
    steps?: number;
    elapsed_s?: number;
    current_tool?: { id?: string; name?: string; label?: string; status?: string } | null;
  };
  activity?: Record<string, unknown>;
  child_chat?: string;
  status?: string;
  state?: string;
  task?: string;
  objective?: string;
  model?: string;
  created?: number;
  updated?: number;
  pending_approval?: { approval_id: string; detail: string; action?: string } | null;
  result?: { message?: string; error?: string } | null;
}

export interface CanvasPlacement {
  col?: number;
  row?: number;
  colSpan?: number;
  rowSpan?: number;
  x?: number;
  y?: number;
  w?: number;
  h?: number;
  z?: number;
}

export interface CanvasCard {
  id: string;
  type?: string;
  title?: string;
  subtitle?: string;
  size?: string;
  aspect?: string;
  priority?: number;
  group?: string;
  tone?: string;
  emphasis?: string;
  icon?: string;
  placement?: CanvasPlacement;
  rev?: number;
  kind?: string;
  html?: string;
  markdown?: string;
  data?: Record<string, unknown>;
}

export interface CanvasBoard {
  version: number;
  title?: string;
  layout?: {
    mode?: "bento" | "stack" | "grid" | "freeform" | "stage" | string;
    gap?: string;
    density?: string;
    width?: number;
    height?: number;
  };
  blocks: CanvasCard[];
}

export interface UiCommand {
  action: "open" | "close" | "focus" | "layout" | "toast";
  surface?: StageTabId;
  path?: string;
  line?: number;
  block_id?: string;
  preview_dir?: string;
  preview_port?: number;
  preview_job_id?: string;
  preview_title?: string;
  preview?: SessionPreview;
  panel_size?: "compact" | "default" | "wide" | "fullscreen";
  sidebar?: "open" | "collapse";
  message?: string;
  tone?: "info" | "success" | "warning";
}

export interface ChatMessage {
  id?: string;
  message_id?: string;
  job_reply_id?: string;
  role: "user" | "assistant" | "system";
  text: string;
  turn_id?: string;
  thinking?: string;
  tools?: ToolCall[];
  widgets?: CanvasBoard | null;
  answered_questions?: AnsweredQuestionGroup[];
  preview?: SessionPreview | null;
  attachments?: Array<Attachment | string>;
  result_status?: string;
  resume?: { allowed?: boolean; reason?: string | null; requires_confirmation?: boolean } | null;
  failure_code?: string | null;
  failure_detail?: string | null;
  steering?: "pending" | "applied";
  speaker?: { id?: string; name?: string; avatar?: string };
  created_at?: number;
}

export interface SessionSummary {
  first_user_message?: string | null;
  session_id: string;
  thread_id?: string;
  title?: string | null;
  updated_at: number;
  pinned?: boolean;
  archived?: boolean;
  status?: string;
  active?: boolean;
  pending_approval?: ApprovalRequest | null;
  lifecycle_status?: string;
  persona_id?: string;
  model_override?: string | null;
  reasoning_effort?: string | null;
  project_id?: string | null;
  project?: ProjectEntry | null;
  remote_active?: boolean;
  active_turn?: { turn_id: string; status?: string; phase?: string } | null;
  task_plan?: { done?: number; total?: number; focus?: string | null } | null;
  remote_host_id?: string | null;
}

export interface SessionDetail extends SessionSummary {
  messages: ChatMessage[];
  turns?: Array<{
    turn_id: string;
    status: string;
    phase?: string;
    tools?: ToolCall[];
  }>;
  active_turn?: { turn_id: string; status?: string; phase?: string } | null;
  live_message?: string;
  live_user_message?: string | null;
  task_plan?: TaskPlan | null;
  canvas_cards?: CanvasBoard | CanvasCard[] | null;
  inline_widgets?: Record<string, CanvasBoard> | null;
  answered_questions?: Record<string, AnsweredQuestionGroup[]> | null;
}

export type WorkTimelineEntry =
  | { kind: "note"; id: string; text: string; step?: number }
  | { kind: "tool"; id: string };

export interface TurnTrace {
  tools: ToolCall[];
  reasoning: string;
  timeline?: WorkTimelineEntry[];
  durationSec?: number;
  taskPlan?: TaskPlan;
}

export interface SessionRun {
  sessionId: string;
  status: "idle" | "streaming" | "waiting_approval" | "error";
  turnId: string | null;
  cursor: number;
  liveText: string;
  liveThinking: string;
  activityLabel: string | null;
  tools: Record<string, ToolCall>;
  toolOrder: string[];
  timeline?: WorkTimelineEntry[];
  workers: WorkerJob[];
  taskPlan: TaskPlan | null;
  inlineWidgets?: CanvasBoard | null;
  answeredQuestions?: AnsweredQuestionGroup[];
  pendingApproval: ApprovalRequest | null;
  pendingApprovals?: ApprovalRequest[];
  browserHandoff: Record<string, unknown> | null;
  computerHandoff?: Record<string, unknown> | null;
  startedAt?: number;
  error: string | null;
  failure_code?: string | null;
  failure_detail?: string | null;
}

export interface NotificationItem {
  id: string;
  schedule_id?: string | null;
  kind: string;
  title: string;
  body: string;
  origin_session_id?: string;
  session_id?: string | null;
  status: string;
  triage?: { priority?: string };
  created_at: number;
}

interface WorkInboxAttentionItem {
  id: string;
  session: string;
  turn?: string;
  title: string;
  kind: string;
  detail: string;
}

export interface EvidenceRef {
  kind: "source" | "artifact" | "screenshot" | "test" | "receipt" | string;
  ref: string;
  accountId?: string;
  observedAt?: number;
  digest?: string;
}

export interface SurfaceAction {
  id: string;
  blockId: string;
  blockRevision: number;
  label: string;
  kind: "local" | "steer" | "operation" | string;
  operationRef?: string;
  script?: string;
  readOnly?: boolean;
  review?: "none" | "required" | "standing_grant" | string;
  expiresAt?: number;
}

export interface EventTriggerItem {
  id: string;
  name: string;
  kind: "kb_change" | "file_change" | "app_alert" | string;
  target: string;
  instruction: string;
  origin_session: string;
  cooldown_secs: number;
  enabled: boolean;
  last_fired_at?: number | null;
  fire_count: number;
  last_error?: string | null;
  created_at: number;
  reflex?: {
    block_id: string;
    action_id: string;
    cadence_secs: number;
    condition_state: "clear" | "active" | "clearing" | string;
    consecutive_failures: number;
    active_turn_id?: string | null;
    last_session_id?: string | null;
    last_outcome?: string | null;
    notify: string[];
    next_check_at?: number | null;
    skill_name?: string | null;
    skill_revision?: number | null;
  };
}

export interface CanvasRevisionSummary {
  revision: number;
  parentRevision?: number | null;
  branchId: string;
  op: string;
  changed?: string[];
  blockCount: number;
  title?: string | null;
  producerRun?: string | null;
  createdAt: number;
}

export interface CanvasBranchSummary {
  id: string;
  headRevision: number;
  count: number;
  blockCount: number;
  updatedAt: number;
  active: boolean;
}

export interface CanvasHistory {
  activeBranch: string;
  headVersion: number;
  branches: CanvasBranchSummary[];
  revisions: CanvasRevisionSummary[];
}

export interface WorkSurfaceSummary {
  id: string;
  originSession?: string;
  originTurn?: string | null;
  revision: number;
  state: string;
  title: string;
  subtitle?: string | null;
  actionCount?: number;
  evidenceCount?: number;
  evidence?: EvidenceRef[];
  updatedAt?: number;
}

export interface WorkSurface {
  id: string;
  workspaceId: string;
  origin: { sessionId: string; turnId?: string | null };
  revision: number;
  branchId: string;
  state: string;
  title: string;
  subtitle?: string | null;
  board: CanvasBoard;
  actions: SurfaceAction[];
  evidence: EvidenceRef[];
  updatedAt: number;
  expiresAt?: number | null;
}

export interface WorkInboxSnapshot {
  attention?: WorkInboxAttentionItem[];
  recent?: Array<Record<string, unknown>>;
  results?: Array<Record<string, unknown>>;
  surfaces?: WorkSurfaceSummary[];
}

export interface BootstrapResponse {
  event_seq: number;
  meta: MetaInfo;
  slash_catalog: SlashCatalog;
  permissions: PermissionsState;
  models: ModelsCatalog;
  agents: AgentPersona[];
  teams: TeamEntry[];
  projects: ProjectEntry[];
  sessions: {
    sessions: SessionSummary[];
    next_offset?: number | null;
  };
  notifications: NotificationItem[];
  work_inbox: WorkInboxSnapshot;
  active_session: SessionDetail | null;
}

export interface GlobalEventEnvelope {
  seq: number;
  kind:
    | "ready"
    | "sessions_changed"
    | "session_updated"
    | "approval_changed"
    | "artifact_changed"
    | "job_changed"
    | "notification"
    | "config_changed"
    | string;
  session_id?: string;
  data?: Record<string, unknown>;
}

export interface SessionFileEntry {
  path: string;
  name: string;
  size?: number;
  is_dir?: boolean;
  mime?: string;
  updated_at?: number;
}

export interface ToastItem {
  id: string;
  title: string;
  body?: string;
  tone?: "info" | "success" | "warning" | "error";
  sessionId?: string;
}

/** Compact turn meter projected from backend `request_budget` events. */
export interface TurnMeter {
  turnId?: string;
  executionMode?: string; executionReason?: string; remainingMs?: number;
  modelCalls: number;
  maxModelCalls?: number;
  inputTokens?: number;
  outputTokens?: number;
  cachedTokens?: number;
  inputReports?: number;
  outputReports?: number;
  cacheReports?: number;
  costUsd?: number;
  /** Last model call's input tokens ≈ current context size. */
  contextTokens?: number;
  activeMs?: number;
  updatedAt: number;
}

export interface RemoteHost {
  id: string;
  label?: string;
  host: string;
  user?: string;
  port?: number;
  identity?: string;
  workdir?: string;
  host_fingerprint?: string;
  host_public_key?: string;
  enable_browser?: boolean;
  enable_desktop?: boolean;
  enable_jobs?: boolean;
}

export interface RemoteState {
  ok?: boolean;
  hosts: RemoteHost[];
  default_host_id?: string;
  active?: boolean;
  host_id?: string;
}

export interface RemoteTestReport {
  ok: boolean;
  connect?: string;
  uname?: string;
  hostname?: string;
  host_fingerprint?: string;
  browser?: string;
  desktop?: string;
  jobs?: string;
  error?: string;
}
