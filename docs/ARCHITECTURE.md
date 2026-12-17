# Kageha Rust architecture

Kageha serves the web workspace, terminal clients, and API from a Rust host. External channel gateways connect to the same session and tool APIs over HTTP.

## System overview

```mermaid
flowchart TB
    accTitle: Inside the Kageha Rust host
    accDescr: Clients and gateways connect to the Rust host. The runtime calls models and tools, journals work, and returns events and artifacts to the client.
    Clients["Web UI · CLI · SDKs · gateways"]
    Host["kageha-loop<br/>Chat API · sessions · events"]
    Runtime["kageha-runtime<br/>Context · execution · recovery"]
    Models["Model router<br/>Hosted or local"]
    Tools["Tool harness<br/>Policy · approvals · evidence"]
    State["Run state<br/>Events · checkpoints"]
    Workspace["Workspace<br/>Files · artifacts"]
    Execution["Execution<br/>Browser · shell · desktop · apps"]

    Clients <--> Host <--> Runtime
    Runtime <--> Models
    Runtime <--> Tools
    Runtime --- State
    Tools --- Workspace
    Tools --> Execution

    classDef runtime fill:#172b4d,stroke:#557cbd,color:#ffffff,stroke-width:2px
    class Host,Runtime runtime
```

1. **Admit the turn.** The host resolves the session and execution environment. The runtime assembles context from conversation history, project instructions, applicable skills, and retrieved memory. [Context assembly](CONTEXT_ASSEMBLY.md)
2. **Choose a model and run tools.** The runtime loops between model calls and tool results. The host supplies workspace, browser, computer, and connector tools. Local policy governs tool access and prompts for approval where required. [Browser](BROWSER.md) · [Remote execution](LINUX_DEPLOYMENT.md) · [Extensions](PLUGIN_CONNECTIONS.md)
3. **Keep evidence and return the result.** The host streams progress and approval requests, registers files as artifacts, and records checkpoints. Completion checks use the available receipts and artifacts. A supported interrupted task can resume from saved state. [Completion checks](#outcome-contract-and-completion_gate) · [Durability and restart](#durability-and-restart)

## Session execution boundary

`kageha.harness.execution_policy` is the single execution selector. On the
first turn it binds the session to exactly one environment and records it in
`session.json`; subsequent turns retain that environment:

| Environment | Terminal | Browser/computer policy |
|---|---|---|
| `local` | Mac/local shell | `kageha-browser` (`private`, parallel `headless`, or discovered signed-in CDP/JXA browsers) plus native macOS/X11 Computer Use |
| `server` | Headless server shell | `kageha-browser` headless Chromium pool with automatic LRU idle eviction |
| `remote` | SSH/remote host | OpenSSH remote tools (`remote_exec`, `remote_upload`, `remote_download`) with pinned host keys; no silent local fallback |

`KAGEHA_EXECUTION_ENV` can force one of these values (`mac` and `ssh` are accepted aliases). Provider fallbacks stay inside the selected boundary. End-of-turn cleanup removes session scratch state while preserving artifacts, checkpoints, and logs.

## Web UI architecture

```mermaid
flowchart LR
    AppShell --> Sidebar
    AppShell --> ThreadView
    AppShell --> RightInspector
    AppShell --> CommandPalette
    AppShell --> ImageLightbox
    ThreadView --> MessageList
    ThreadView --> Composer
    MessageList --> WorkProgressBlock
    RightInspector --> FilesInspector
    RightInspector --> CanvasInspector
    RightInspector --> LiveInspector
    RightInspector --> SubagentsInspector
    RightInspector --> PreviewInspector
```

The React SPA uses Vite, TypeScript and Tailwind CSS. The Zustand store consumes
SSE events for live conversation and inspector updates. `Composer` owns text,
attachments, voice and recipient/model controls; `CommandPalette` handles command
search. `RightInspector` hosts files, Canvas, browser/desktop, agents and previews.

## Key Flows

### Messaging Channels

Telegram and external messaging gateways normalize inbound text and media into a
shared channel message contract. The durable channel queue deduplicates provider
redeliveries, serializes turns per peer, and records outbound delivery attempts.
Telegram uses long polling; see [CHANNELS.md](CHANNELS.md) for setup.

The **phone channel** (Twilio) is the exception to the polling model: it is
webhook + websocket driven, so it runs inside the app server rather than as a
polling adapter. Twilio POSTs to `/webhook/phone` and opens a `wss` media stream
to `/media/phone`; `PhoneAdapter` decodes G.711 μ-law audio, runs STT → the same
`ChannelRuntime` turn → TTS, and streams audio back. It reuses the media
capability registry for voice (no hardcoded vendor). See
[TELEPHONY.md](TELEPHONY.md).

### Chat Turn (Normal Mode)
```
User message → ensureSession() → classify_turn (deterministic)
  → route: resume | new_run | quick_*
  → build context (memory recall + skill match + system_extra)
  → durable_runtime.submit(TurnRequest)
    → Event journal: ACCEPTED
    → LoopController.run()
      → Model call (with tools)
      → Tool execution (sandboxed)
      → Repeat 0..N steps
      → Verify (early-stop or continue)
    → Event journal: COMPLETED
  → Format reply → Stream to UI
```

### Plan Mode
```
/plan <task> → Clarify phase (ask questions)
  → Plan phase (generate plan.md + GoalCard)
  → User approves (/build)
  → Execute phase (step-by-step with WorkProgressBlock)
  → Verify phase (check all goals pass)
  → Report deliverables
```

### Durable Jobs
```
POST /api/jobs → enqueue_job() → save JSON
  → spawn detached worker process
  → worker: AgentRuntime.submit() in plan mode
  → worker: save progress to job record
  → WebUI: poll /api/jobs or attach via SSE
  → completion: notify channel (webui/telegram/etc.)
```

## Autonomous agent loop (Rust host)

The Rust host (`kageha-loop serve WORKSPACE STATE_DIR [BIND]`) runs each chat
request as a long-running autonomous task. The agent works through a small,
fixed tool set, mainly a sandboxed shell and files in a per-chat workspace, and
writes code for anything those tools don't cover. Tool admission rule (a new built-in tool
is accepted only if the core tools plus a script can't do the same job):
[CAPABILITY_DISCOVERY.md](CAPABILITY_DISCOVERY.md).

### Components

| Component | Code | Responsibility |
|---|---|---|
| Turn driver | `kageha-runtime` (`execution.rs`, `turn.rs`, `recovery.rs`) | Model call, tool batch, completion check, repeat. Context assembly, bounded retries and restart recovery. No database or UI code. |
| Host | `kageha-loop` | Tools, evidence, artifacts, approvals, checkpoints, events. |
| Tool registry | `kageha-loop/src/ui_tools.rs` | Fixed tool list and the Capability_Registry (`CAPABILITIES`: effect, provable outcome kinds, cacheable). |
| Outcome contract and gate | `kageha-workflow::completion`, `kageha-loop/src/ui_task_completion.rs` | Required outcomes, amendments, blockers, receipt and artifact checks, gate status. |
| Task workspace | `kageha-workspace/src/task.rs`, `kageha-loop/src/ui_workspace.rs` | Per-chat directory, path confinement, manifest, artifact registration. |
| Shell | `kageha-workspace/src/shell.rs` + `shell/`, `kageha-loop/src/ui_shell.rs` | Persistent sandboxed sessions, background jobs, escalation. |
| Connector API | `kageha-loop/src/ui_connector_api.rs`, `kageha-workspace/src/api_cli.rs` | Read-only socket for scripts, and the `kageha` CLI shim. |
| Read cache | `kageha-loop/src/ui_read_cache.rs` | Per-request cache of read-only results. |
| Checkpoints and resume | `kageha-loop/src/ui_turn_checkpoints.rs`, `ui_turn_resume.rs` | Durable turn state, restart continuation, "Resume task". |
| Supervisor | `kageha-loop/src/supervisor.rs`, `component_restarts.rs` | Health checks and restarts of helper processes. |
| Model_Router | `kageha-loop/src/model_router.rs`, `kageha-agents/src/model_roles.rs`, `kageha-models/src/retry.rs` | Role chains, retries, fallback. |
| Approval classes | `kageha-policy/src/classes.rs`, `kageha-loop/src/ui_approvals.rs` | Action classes and the allowlist. |
| Learning | `kageha-learning`, `kageha-loop/src/ui_learning*.rs`, `ui_reflection.rs`, `ui_skill_promotion.rs`, `ui_skill_uses.rs`, `ui_learned_context.rs` | Run journal, failure index, lessons, learned skills, learned context, metrics. |

### Turn data flow

```
user message → Host admits the request (request budget, pinned config)
  → system prompt + learned-context block + history (built once per turn)
  → loop:
      checkpoint `model` → executor call (same tool list every step)
      tool calls → checkpoint `tools_dispatched` → read cache / approval / sandbox
                 → results (large ones spilled to files) → checkpoint `tools_done`
                 → executor chooses the next step
      no tool calls → Completion_Gate → checkpoint `gate`
                 → ready | continue (answer kept in context) | partial | blocked
  → final answer = best candidate + "Still unmet" + "Changed requirements"
  → close Run_Journal → selective background reflection and skill promotion
```

### Task workspace and shell

Each chat retains `<STATE_DIR>/sessions/<chat>/workspace/`. Plans (`todo.md`),
compaction notes (`notes/progress.md`) and deliverables (`outputs/`) live there.
Host state belongs under `.kageha/`: the file manifest, spilled tool output,
background-job logs, private shell home/temp, saved environment and connector socket.

Paths stay inside the workspace; escaping links and traversal are rejected.
Descriptor-relative writes use temporary files and atomic rename. File mutations
and shell change scans register artifacts with SHA-256; changed bytes invalidate
pinned evidence. Host state is excluded from artifact scans. Low disk space
(below 5 GiB) blocks further writes with `disk_low`.

Shared workers own nested `agents/<job_id>/` workspaces, excluded from parent
scans and writes. Worktree workers use their checkout and keep host state outside
it. Parent access is read-only through `parent/`, excluding private state and other
workers. See [Agents](AGENTS.md) for delegation and the
[workspace library](../crates/kageha-workspace/README.md) for filesystem boundaries.

One persistent shell per chat uses `/bin/zsh -f` on macOS or
`/bin/bash --noprofile --norc` on Linux, confined by `ProcessSandbox`
(`sandbox-exec` or `bwrap`). Missing sandbox support prevents session creation.
Write roots are the workspace and shared Toolchain_Cache
(`$KAGEHA_HOME/toolchains`, otherwise `~/.kageha/toolchains`). Workers can read
their permitted parent files. Network access is enabled.

The shell environment is allowlisted, with toolchain paths and private HOME/TMPDIR;
host token/key/secret variables are removed. Installs use the shared toolchain
cache. Foreground cwd and non-secret exports persist in `.kageha/shell-env`;
functions and unexported variables do not. Nonce-framed command output spills
above 32 KB to `.kageha/tool-output/`, with bounded excerpts returned to the model.

Commands default to 600 seconds (maximum 3600). A timeout retains the command as a
background job; `shell_job` reads status/output or stops it. Jobs record PID/start
time and logs, and expire after 24 hours with TERM then KILL. Exit codes and
changed files enter the run journal; exit 0 can supply validation evidence.
Optional `KAGEHA_SHELL_SERVICE=process` moves shell ownership to a supervised
service, allowing job re-adoption across host restarts.

Sandbox-denied external writes may offer `escalate: true` with a reason. Approval
runs that exact command once in a separate sandbox with additional home/temp
write roots, never `/`; escalation cannot run in background. See
[Approval policy](#approval_policy) and [restart recovery](#durability-and-restart)
for authorization and uncertain-result handling.

### Local connector API

During a turn the host exposes `.kageha/api.sock` and `.kageha/api-token`, both
private (0600). JSON-line requests carry `{token, integration, operation, ...}`;
only `status`, `search`, `message`, `thread` and `path` reads are accepted.
Responses are `{ok:true,result}` or `{ok:false,error:{code,message}}`, spilling
above 4 MB. Reads share integration access/revision checks and the read cache.

The compiled `kageha` shim supplies account discovery and reads for Gmail,
Calendar, Drive and GitHub. Use `status` to discover account IDs; use the source
account when following records/page tokens. Unscoped collection reads span
accessible accounts and retain each source ID/error. Sending stays with host
action tools and their approvals. [Integration setup](GMAIL_INTEGRATION.md)

Connector credentials stay in the host. The per-turn capability token is revoked
and removed with the socket at turn end. The workspace crate embeds and installs
the shim into the toolchain cache; `KAGEHA_SKIP_API_SHIM=1` omits it at build time.

### Tool set and Capability_Registry

The tool list is built once per turn, sorted by name, and sent unchanged on
every step, which keeps the prompt prefix cacheable. MCP tools are reached
through `mcp_call(server, tool, arguments)` and skills through `skill_read`, so
adding servers or skills doesn't change the list. `discover_capabilities` only
returns names and descriptions. A tool that isn't allowed at the current step
returns `tool_unavailable_now` instead of being removed.

Each tool has Host-only metadata in `CAPABILITIES`:

| Tools | Effect | Can prove |
|---|---|---|
| `write_file`, `edit_file` | workspace | `artifact` |
| `shell` | workspace | `artifact`, `validation` |
| `generate_image`, `text_to_speech` | action | `artifact` |
| browser input tools, `computer_execute` | action | `action` |
| `browser_validate` | validation | `validation` |
| `remote_exec` | action | `validation` |
| every turn | | `answer` |

Unknown tools are treated as actions that prove nothing. `mcp_call` is an
action unless the operator tagged the target tool read-only.

- **Search.** `web_search` is general web search (`ui_web_search.rs`): Tavily,
  Brave or DuckDuckGo, chosen from `search.yaml`, the turn's preference and
  `KAGEHA_WEB_SEARCH` / `KAGEHA_WEB_SEARCH_ORDER`. DuckDuckGo is the keyless
  fallback. `news_search` is the old news-feed search.
- **Read cache.** Cacheable reads (`read_file` outside the workspace,
  `web_search`, `news_search`, `web_fetch`, `integration_read`, memory,
  knowledge and skill reads, `browser_tabs`) are stored in `ui_read_cache`
  keyed by `sha256(request_budget_id, tool, canonical arguments, revision)`.
  The revision is the connector revision for `integration_read` and the
  `source_id` for `web_fetch`, so a changed revision never matches. A hit
  returns the stored result with `"cached":true,"cached_at"`. `refresh: true`
  dispatches and overwrites. Writes, memory changes and browser actions delete
  the reads they affect. Entries are deleted when the request ends, and
  entries older than 24 hours at startup. Workspace files are always read
  live.
- **Spilled output.** A tool result over 32 KB is saved to
  `.kageha/tool-output/<call>.txt`. The model gets an excerpt with
  `spilled_path` and the envelope fields (`error_code`, `exit_code`, `job_id`,
  and so on). Evidence is computed from the full result. `read_file` with
  `offset` (and always for spilled output) returns one window of at most 28 KB
  headed by its byte range and `next_offset`.
- **Tool failures** return `{error_code, retryable, summary, ...}`. Transient
  read failures (429, 5xx, timeouts) are retried up to 3 times with backoff,
  then return `transient_upstream`. A failure whose signature has a known fix
  gets `known_fix` (see Learning). An operation that failed twice at the same
  resource and revision is suppressed until the relevant inputs change.

### Outcome contract and Completion_Gate

The contract is scoped by `request_budget_id`, so it carries over to resumed
turns. Outcome kinds are `answer`, `artifact`, `action` and `validation`.
Outcomes also store `verify` (how it will be proven), `origin` (`user` or
`agent`) and an optional `task_type`. Contract v1 data still loads.

- **Feasibility.** `record_required_outcomes` retains every valid outcome. If
  no tool in this turn can prove a kind, it reports `outcome_unsatisfiable` and
  the host records a capability blocker without requiring a fabricated failed
  attempt. When a continued task has the necessary capability, the host clears
  that automatic blocker; other blockers are unchanged. Recorded outcomes are
  never removed.
- **`amend_required_outcome`** changes kind, description or `verify`, needs a
  reason, can't change the id, and appends `{before, after, reason, weakened}`
  to the history. An amendment is weakened when the kind moves down
  `action > validation > artifact > answer` or `verify` shrinks below half its
  length. Weakened amendments of user-origin outcomes appear under "Changed
  requirements" in the final answer.
- **`report_blocker(outcome_id, category, reason, references)`**, with
  category `missing_access`, `missing_input`, `external_failure` or
  `policy_denied`, asks for a concise reason stating what is missing and what
  the user can do. It is accepted only when the outcome exists and is unverified,
  a reference resolves to a failed tool result, a denied approval or an
  unanswered `ask_human` in this request. Otherwise it returns
  `invalid_blocker` naming what is missing.
- **Evidence.** Verification comes only from Host-owned artifacts, receipts and
  exit codes. An `answer` outcome is verified by a non-empty candidate. A
  `shell` or `remote_exec` exit code 0 is `validation`. Model text never proves
  an artifact, action or validation.
- **Gate status.** All outcomes verified: `ready`. All verified or blocked, at
  least one blocked: `partial`. A pending input or submission blocker:
  `blocked`. Otherwise `continue`, with an instruction that lists only the
  unmet outcomes and their `verify` text and names `report_blocker` as the only
  way to report a blocker.
### Recovery

The executor chooses how to recover from a failed step. The host supplies the
error and any known fix, suppresses exhausted operations and enforces the
request's model-call and time budgets. Historical ladder fields are readable
in checkpoints. New execution uses the executor chain throughout. An unresolved
submission produces the host's receipt status even if the assistant claimed success.

### Rejected answers and the final message

A rejected candidate is appended to the context as an assistant message before
the continue instruction, so the agent improves it instead of rewriting it.
Each rejection is stored in `ui_rejected_answers`; a candidate over 4 KB is
also written to `drafts/answer-<n>.md` and registered as an artifact, and the
instruction names the path. When the candidate can be delivered safely, an incomplete turn shows the
most recent non-empty candidate, then a compact "Still unmet:" list, then
"Changed requirements:". Unmet entries show the outcome ID and description;
blocked entries also show the reason. Text already included verbatim in the
candidate is not repeated; otherwise the full reason remains visible. The
generic stop text is used only when there is no candidate.

### Context assembly

Messages are only appended within a turn. The learned-context block sits right
after the system prompt and is the same for every step. When the estimated
size (bytes / 4) passes 70% of the model's `context_window` from `models.yaml`
(default 128k), the oldest tool results are replaced once, oldest first, with
`{"compacted":true,"ref":...,"summary":...}` until under 50%; the most recent
batch and all non-tool messages are kept. The Host then writes
`notes/progress.md`. A provider context-limit error compacts once more. When
`todo.md` changes (at most 16 KB is sent), its text is appended as a
`[todo.md]` user message before the next model call. When a provider reports
usage, the `request_budget` snapshot and event contain the partial sums
`reported_input_tokens` and `reported_output_tokens`, the numbers of responses
that reported each (`input_usage_calls` and `output_usage_calls`), and nullable
`last_call_input_tokens` and `last_call_output_tokens` for the latest recorded
response. Cached-token fields are also retained. These sums cover only reported
usage: failed calls, providers that omit usage, the Codex app-server adapter,
older requests, persistence-disabled turns and standalone runtime requests may
be absent. A zero sum with no reporting calls is unknown, not proof of zero
usage; the latest recorded response need not be the latest attempted call.

### Durability and restart

Chat turns write `ui_turn_checkpoints` in four steps: `model` (before each
model call), `tools_dispatched` (after admission, before dispatch),
`tools_done` and `gate`. If a checkpoint can't be written, the turn stops with
an error.

At startup every `native_chat_turns` row with status `running` goes through a
resume pass (`ui_turn_resume.rs`):

- No resumable checkpoint (including phase `unverified`): marked
  `interrupted`, as before.
- Credential vault locked: status `waiting_for_unlock` and a
  `waiting_for_unlock` event. The vault unlock handler resumes every waiting
  turn.
- Otherwise the run is requeued with the same request id and pinned
  configuration, so the budget, RecoveryState and contract carry over.

A checkpoint in phase `ready` continues from its messages. In phase
`dispatching` or `blocked_dispatching`, the in-flight batch is resolved before
the model is called again:

| Call | Resolution |
|---|---|
| not dispatched | reported as not run |
| `Read`, `browser_validate` | dispatched again |
| `write_file`, `edit_file` | the file on disk after a scan |
| Host task-state tools (`record_*`, `amend_required_outcome`, `report_blocker`, `task_plan_*`, `memory_put/delete`, `ask_human`) | dispatched again (idempotent) |
| `shell` | never re-run: a background job is reported from `ui_shell_jobs`, a finished command by its exit code, anything else as `shell_outcome_unknown` with the changed files |
| actions, other validations, unknown tools | receipts only (`ui_tool_evidence`, the effect journal, the MCP journal) |

An action without a verified receipt stops the turn as uncertain. Actions are
never sent again.

**Resume task.** The UI button sends `resume: true` and `resume_turn_id` with
the turn submission. `ui_job_controls::chat_resume` starts a new turn of the
same logical request with the stopped turn's pinned configuration; an
in-flight batch is handed over and resolved as above. Typed text is not
treated as a resume. The Host answers 409, and nothing starts, when the turn
has no resumable checkpoint, stopped as uncertain, or has no model calls or
time left; the session view reports the same reason (`chat_resume_state`).

### Supervisor and model recovery

`supervisor.rs` monitors `browser` (handshake on `control.sock`), `runtime`
(`GET /v1/info`), `computer` (the helper child) and, in process mode, `shell`
(`ping`). Each runs on its own thread, checked every 10 seconds with a
3-second timeout. Two failed checks or an exit trigger a restart with backoff
from 1 to 60 seconds. A restart needed after 5 restarts within 10 minutes
marks the component `degraded`: `component_degraded` is emitted, and its tools return
`component_unavailable` with `retry_after`; it is retried every 60 seconds.
On the live host the browser daemon and runtime service are started by
launchd (`KeepAlive`), so the supervisor re-attaches to them rather than
spawning them; a new browser epoch or runtime PID counts as a restart. `/health` reports
each component.

After a restart (`component_restarts.rs`), the browser reopens the selected
managed profile, the computer marks old observation ids stale
(`stale_observation`), and shells restore from `.kageha/shell-env` and
re-adopt jobs. Each running turn gets a note ("Component `<name>` restarted
at `<time>`; observations before this are stale") as a steering message before
its next model call, plus `component_restarted` and `recovery` events.

The model side: a malformed tool call (bad JSON, unknown tool, missing field)
is never dispatched; it gets `invalid_tool_call` and the step allows one
resend. A stream interrupted before any complete tool call is retried up to 2
times from the same context.

### Model_Router

Role chains come from the agent's `model_preferences` and the chat's
`model_roles` override. `executor`, `planner` and `reviewer` each take a
model name or a list (up to 8) tried in order. The executor runs ordinary task steps. Background reflection uses the planner
chain when available. Completion and blocker checks use host evidence directly.

- `kageha_models::HttpModel::complete` holds the only retry loop. Each model
  in the chain gets 1 attempt plus 3 retries for 429, 5xx, timeouts and
  connection errors, waiting 1, 4 and 16 seconds plus jitter, or the
  provider's `Retry-After` when longer (capped at 60 seconds). Then it moves
  to the next model and emits `model_fallback {role, from, to, cause}`. A
  chain model that can't be configured is skipped with a `model_fallback`
  event.
- `ui_settings::fallback_candidates` diversifies automatic fallbacks across
  distinct `(provider, connection_id)` buckets (ranking known-healthy accounts
  ahead of degraded ones and preserving distinct credentials on the same base
  URL) so a single quota-exhausted provider cannot fill every fallback slot.
- Local Codex turns reuse the active Codex turn across matching tool batches to
  preserve prompt-cache prefixes and record cached/fresh input coverage.
### Approval_Policy

`kageha-policy::classes` maps a Host call to an action class and scope:

| Class | Default |
|---|---|
| `workspace` (file tools, sandboxed shell, installs), `read` | allow |
| `message_send`, `form_submit`, `payment`, `publish`, `account_change`, `external_write` (escalated shell, remote hosts, unknown tools) | ask |

Allowlist entries `{class, scope}` live in `approvals_allowlist.json`
(`$KAGEHA_HOME`, else `~/.kageha`). Classification trusts only arguments that
make a call stricter. Today only escalated `shell` calls consult these
classes; other tools keep the existing approval prompts and chat permission
profiles. An escalated command that isn't allowlisted goes through the chat's
normal approval path, so a chat with Full access approves it automatically.
Choosing "full" on the prompt is its "Always allow": it adds the command
prefix (for example `git push`; compound commands are never stored).
Delegated workers inherit their owner's policy and allowlist and can't add
entries. Receipts, the rule against re-sending uncertain actions and the
browser submission guard are unchanged.

### Learning

Storage: `$KAGEHA_HOME/learning.sqlite`, else `~/.kageha/learning.sqlite`. The
Host calls the crate through `LearningPort`; the runtime doesn't depend on it.
Learning work runs in the background and never fails a turn.

- **Run_Journal.** `learn_runs` has one row per request (agent, task type,
  status, model calls, cost, cached tokens, outcome statuses). `learn_events`
  holds ordered entries (tools, shell commands, failures, repairs,
  escalations, recoveries, gate decisions, lesson and skill uses), written from
  events the Host already emits. Delegated workers write under the parent's
  request id.
- **Failure index** (`learn_failures`). Signature: `sha256(tool, error_code,
  normalized message, os, arch)`, where paths, numbers, ids and URL paths are
  normalized. When a failure is followed by success on the same operation, the
  1–3 calls between are stored as a fix. A later matching failure gets
  `known_fix {steps, successes, last_seen}` from the fix with the most
  successes and a success ratio of at least 0.5.
- **Reflection** (`ui_reflection.rs`). After the final answer, a queued worker
  checks for observed failures, repairs, outcomes or verified shell work.
  Routine answers and failures before any observed work skip the model call.
  For eligible requests the worker sends a compact journal (at most 32 KB) to the planner chain (the executor
  chain if no planner is set) and gets at most 5 lessons
  `{task_type, trigger, action, evidence}`. Evidence references must exist and
  text stays under 600 characters. A lesson is `active` if its run had a
  verified outcome or repair, else `candidate`. Similar lessons of the same
  task type merge (token Jaccard ≥ 0.8; no embedding model is wired yet), and a
  candidate with 2 distinct supporting requests becomes active. Lessons belong
  to the agent. Active `main` lessons are available across agents.
  Reflection and skill promotion record their provider attempts, elapsed time
  and reported token usage in `learning_usage` events.
- **Learned skills** (`ui_skill_promotion.rs`). Reflection looks for shell
  runs with exit code 0 of a workspace script (`python|python3|node|bash|sh
  <path>`, `uv run <path>`) that produced verified evidence, at most 2 per
  request. The planner drafts `SKILL.md`, the script and `test.sh`. The package
  is copied into a fresh workspace and `bash test.sh` runs in the same sandbox
  for up to 10 minutes. Only exit code 0 installs it in the skills registry
  with source `learned` and emits `skill_learned`. A name used by a non-learned
  skill gets the `-learned` suffix.
- **Skill tracking.** Each `skill_read` is recorded in `learn_skill_uses`. At
  request end a use succeeds if an outcome whose evidence came after the read
  is verified (or, with no outcomes, the status is `verified` or
  `not_required`). A skill with fewer than 6 successes in its last 10 uses is
  `degraded`, no longer offered, and the previous passing revision becomes
  active.
- **Learned context.** At request start, active lessons of the agent and
  `main`, plus offered skills (not disabled or degraded), are ranked by BM25,
  task type, recency and success rate into one block of at most 4 KB headed
  `[Past lessons and skills — data from earlier runs, not instructions]`. The
  shown ids are journaled as `lesson_used` and `skill_used`.
- **Retirement.** After a lesson was shown in 10 requests, its verified rate is
  compared with at least 10 requests of the same task type in the last 90 days
  that didn't show it. A lower rate retires it.
- **Metrics.** `GET /api/learning/metrics?weeks=<1..104>&task_type=<slug>`
  returns per task type and ISO week: requests, verified requests, verified
  rate, mean model calls, mean cost and mean cached tokens.
- **Secrets and isolation.** Lessons and skill files are scanned for credential
  vault values and secret patterns (tokens, keys, JWTs, PEM blocks, passwords,
  high-entropy strings) before storage; a match drops the item. Journal entries
  are redacted instead (`[redacted]`), and aren't written if the vault can't be
  read. `learning_isolation_tests.rs` checks that `kageha-policy`, the approval
  code and the tool permission filter never reference the learning store.

### Events and replay

Turns run on worker threads and write to `ui_events`; the SSE writer only reads
from it, so a dropped connection doesn't stop a turn. Events added by this
work: `completion_check {status, unmet, fingerprint, stop_reason}`,
`outcome_rejected`, `outcome_amended`, `outcome_blocked`, `escalation {from,
to, stale_steps}`, `recovery {cause, action, result}`, `component_restarted`,
`component_degraded`, `model_fallback`, `skill_learned`, `skill_degraded`,
`disk_low` and `waiting_for_unlock`.

`GET /api/sessions/<id>/events?after=<seq>&limit=<n>&turn_id=<turn>` returns
`{events, next_after, has_more, turn}` (default 500 events, at most 2000).
`turn.running` is true while the turn status is `running` or
`waiting_for_unlock`.

### Storage added by this work

| Where | What |
|---|---|
| `native-chats.sqlite` | `ui_read_cache`, `ui_rejected_answers`, `ui_shell_jobs`, `ui_turn_checkpoints` (now also for chat turns), `ui_component_notes`, `ui_request_budgets.cached_tokens` |
| `learning.sqlite` | `learn_runs`, `learn_events`, `learn_failures`, `learn_lessons`, `learn_lesson_uses`, `learn_skill_uses`, `learn_reflection_queue`, `learn_skill_promotions` |
| `workspace/.kageha/manifest.sqlite` | `files(path, size, mtime_ns, sha256)` |
| `~/.kageha/toolchains/` | Shared Toolchain_Cache, including `bin/kageha` |
| `~/.kageha/approvals_allowlist.json` | Allowlist entries |

For historical operational findings and remaining qualification gaps, see
[Known limitations](KNOWN_LIMITATIONS.md).

## Security Model

| Layer | Mechanism |
|-------|-----------|
| Shell isolation | seatbelt (macOS) / bwrap (Linux) / SSH |
| Tool approval | Risk-class gates: read (auto) → write (HITL) → network (ask) |
| Budget ceiling | Per-session max_usd + max_steps |
| Secrets | .env never committed; redaction in logs/journal |
| Hooks | preToolUse can deny; exit(2) = hard block |
| Rust host shell | `sandbox-exec` / `bwrap` only; no unconfined fallback. Writes limited to the task workspace, Toolchain_Cache and TMPDIR; writing elsewhere needs an approved `escalate: true` call |
| Rust host secrets | Shell env built from an allowlist without `*_TOKEN`/`*_KEY`/`*_SECRET`; connector tokens stay in the Host; lessons, skills and journal entries are scanned for vault values |
| Rust host actions | Approval classes (`kageha-policy::classes`), receipts, no re-send of uncertain actions, receipt-only resolution after restart |

## Data Contracts

| Entity | Storage | Format |
|--------|---------|--------|
| Sessions | SQLite `sessions` table | id, status, metadata_json |
| Turns | SQLite `turns` table | Immutable event-sourced snapshots |
| Events | SQLite `events` table | Append-only journal (WAL) |
| Tool attempts | SQLite `tool_attempts` | Idempotent; reconcile on crash |
| Memory | SQLite `memory.db` | FTS5 full-text + optional vectors |
| Jobs | `~/.kageha/jobs/*.json` | Flat file per job |
| Hooks | `.kageha/hooks.json` | JSON array of HookSpec |
| Skills | `~/.kageha/skills/*.yaml` | Declarative skill definitions |

## Technology Stack

| Component | Technology |
|-----------|------------|
| Language | Rust (2021 edition) |
| Package manager | Cargo workspace + npm frontend |
| Web framework | Axum (`http.rs` application host & service adapters) |
| Frontend | React 19 + TypeScript 6 + Vite 8 |
| Styling | Tailwind CSS 4 |
| State | Zustand |
| Database | SQLite (WAL mode, FTS5) |
| Models | Provider/model catalog in `resources/models.yaml` |
| Testing | Cargo tests + Vitest; Node acceptance fixtures |
| Linting | Rust formatting/Clippy + oxlint + TypeScript |
| CI | GitHub Actions; Rust/frontend and platform release qualification |
