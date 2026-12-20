# Usage

Day-to-day use of Kageha after [setup](SETUP.md).

## After setup

Start Kageha, sign in, and connect one chat provider. You can change providers later in **Settings → Models** and switch available models in the composer. [Release quick start](../README.md#quick-start) · [Build from source](../README.md#build-from-source)

## First session

In the WebUI composer:

| You type | What happens |
|----------|----------------|
| A normal question | Model answers; may use tools |
| `/plan` then a task | Clarify if needed → research → `plan.md` → wait for `/build` |
| `/goal` then a task | Execute now toward a verifiable outcome; HITL on risk |
| `/normal` | Default conversational depth |
| `/build` | Execute the pending plan |
| `/help` | List commands |
| `/computer <task>` | Native macOS / X11 desktop control |

Use the composer’s model selector to switch among configured models.

## Modes

Modes change policy (clarify, plan approval, verify) — not the codebase.

| Mode | Enter | Behavior |
|------|-------|----------|
| `normal` | default | Everyday Q&A and small edits |
| `plan` | `/plan` | Clarify → research → editable `plan.md` → `/build` |
| `goal` | `/goal` | Execute now; living goal card; Approve / Deny / Suggest on risk |

Example:

```text
/plan
Build a CLI that converts markdown folders to a static site.
```

Edit `plan.md` or reply with changes, then `/build` when ready.

On approval prompts you can **Approve**, **Deny**, or **Suggest** steering text.

In the Rust WebUI, Normal can switch to drafting a Plan when the work needs a
structured approach. The draft needs your Build approval before execution.
An active Goal can draft or revise a working plan while it continues toward
the original objective.

Goal mode saves verified progress and starts the next turn automatically on the
same task and request budget. After saving a checkpoint, the outgoing turn
issues no further model requests or tool calls. The Goal completes once its
required outcomes are verified. It can stop for a pause, an unresolved
prerequisite, an uncertain action receipt, or an exhausted budget.

## WebUI

- Composer + **Enter** to send (Shift+Enter = newline)
- `/` slash commands, `@` project files / artifacts, and **Point** (`Click to Point, or drag A → B to Link`) to spatially pin or connect Canvas cards, Browser, Computer, Preview, or Files directly into your prompt with live edge-docked S-curve beams and clickable chat pills
- **Cmd/Ctrl+K** command palette & unified workspace recall across threads, Canvas boards, and pinned apps
- Harness selector (**Freehand**, **Guided**, **Lean**), execution mode (**Auto**, **Standard**, **Persistent**), model & reasoning effort picker, access selectors, and **Live** voice + Dual-Brain Canvas / desktop HUD toggle in the composer
- Thread header meter chip showing model call count and provider prompt-cache/token coverage
- Split-pane inspector: **Files** (images, GIFs, MP4/WebM videos, audio, PDFs, HTML, and source files), **Preview** (live static/dev web apps), **Canvas** (interactive widgets, 1 Hz live local bindings, **Freeform** touch/mouse drag-resize, **Draw-Back** sketching, and **Keep as App** pinned refresh), **Browser**, and **Computer** (macOS & Linux X11 desktop control + optional transparent HUD/AR visor)
- **Knowledge** sidebar view: **Memory** (global & per-session continuity), **Knowledge Bases** (living multi-format collections with hybrid BM25 + semantic RRF retrieval and folder/URL auto-resync), and **Project Brain**
- Approval banner: Approve / Deny / Suggest

The packaged launcher stores chats and settings under `~/.kageha-local` by default. Use the same `KAGEHA_DATA_DIR` when starting an alternate instance or retrieving its sign-in token.

## Messaging channels

See [CHANNELS.md](CHANNELS.md) for Telegram polling, allowlists, media behavior, and security notes.

## Custom agents and teams

Address a specialist agent by name anywhere — composer, CLI, or messaging channel:

```
@researcher find the top 5 AI companies hiring in Vancouver
@writer draft a cover letter for the Elastic role
&research-writers write a report on LLM trends
```

Create agents with their own instructions, pinned skills, and private knowledge:

```bash
kageha agent create researcher \
  --name "Researcher" --avatar "🔬" \
  --prompt "You are a deep research specialist. Always cite sources."

kageha team create research-writers \
  --name "Research Writers" \
  --agent researcher --agent writer --mode coordinate
```

Pin a default agent for a project directory:

```bash
kageha agent set-default job-hunter   # auto-activates in this dir
```

See **[AGENTS.md](AGENTS.md)** for the complete reference.

For frontend development, start the Rust service using the [source launcher](../README.md#build-from-source), then run Vite in a second terminal.

```bash
npm --prefix frontend run dev
```

Vite proxies `/api` (including the Live desktop WebSocket) to port 8788.

## Tool availability

Use `discover_capabilities` to check which capabilities the current agent can use. Access depends on the active services, connected accounts, execution surface, and permissions. The Browser panel switches between managed private/headless browsing and discovered signed-in browsers, while SSH Remote provides isolated execution on a pinned remote host. [Capability discovery](CAPABILITY_DISCOVERY.md)

## Skills

In **Settings → Skills**, enter the absolute path to a local package directory
or its `SKILL.md`. For a GitHub or public `SKILL.md` link, ask the default
agent in chat to preview the package for approval. Installed skills appear
in Skills settings. During a task the agent finds relevant skills through
`discover_capabilities` and opens the chosen instructions with `skill_read`.

## Project Brain

Project Brain gives the agent persistent, per-project context. Drop a few
markdown files in your repo root and Kageha loads them into the system prompt
on **every turn** — so the model always knows your conventions, stack, and
guardrails without you repeating them.

### What it looks for

| Location | Behavior | Example |
|----------|----------|---------|
| `AGENTS.md` | Root instructions (first match wins) | Project overview, coding standards |
| `KAGEHA.md` | Root instructions (fallback) | Same as above |
| `CLAUDE.md` | Root instructions (fallback) | Alternate root instructions |
| `.cursorrules` | Root instructions (fallback) | Legacy editor rules file |
| `.cursor/rules/` | Root instructions (merged, fallback) | Legacy editor rule directory |
| `.kageha/rules/*.md` | **Stacking** rules (up to 24 files) | Scoped conventions |
| `.kageha/commands/*.md` | Slash-command recipes | `/project:review` |

### Root instructions (first match only)

Create one file at the repo root. Kageha checks candidates in order and uses
the **first** one found — they do not stack:

```bash
# AGENTS.md — preferred
cat > AGENTS.md <<'EOF'
# Project conventions
- Python 3.11+, fully typed
- Use uv for all dependency management
- Prefer functional, stateless components
- Never commit .env or secrets
EOF
```

### Rules (all stack)

Files under `.kageha/rules/` are **additive** — every matching file loads.
Each can carry an optional frontmatter `globs` filter so a rule only applies
when relevant files are touched:

```bash
mkdir -p .kageha/rules

# .kageha/rules/python-style.md
cat > .kageha/rules/python-style.md <<'EOF'
---
globs: ["**/*.py"]
---
- Use type hints on all function signatures
- Prefer pathlib over os.path
- Line length: 100
EOF

# .kageha/rules/frontend.md  (no globs → always on)
cat > .kageha/rules/frontend.md <<'EOF'
---
globs: ["src/**/*.tsx", "src/**/*.ts"]
---
- Functional components with hooks
- IBM Plex Sans / Mono font stack
- Tailwind utility classes only
EOF
```

A rule with **no globs** is always included. A rule **with globs** is included
on the first turn and whenever the agent edits files matching the pattern
(keeping context lean on unrelated turns).

### Commands (slash recipes)

Files under `.kageha/commands/` become project-scoped slash commands:

```bash
mkdir -p .kageha/commands

# .kageha/commands/review.md
cat > .kageha/commands/review.md <<'EOF'
Review the current diff for:
1. Correctness bugs
2. Security issues (injection, auth, data exposure)
3. Missing error handling
Report findings sorted by severity.
EOF
```

Type `/project:review` in chat to expand it into your message.

### How it reaches the model

1. On each turn, Kageha reads the brain files from the project root.
2. `render_project_brain()` assembles them into a `## Project instructions`
   block (root file first, then matching rules, then command names).
3. That block is appended to the **system prompt** and sent to the LLM —
   it is not searched at query time, it is preloaded every turn.

Limits: 12 000 chars per root file, 4 000 per rule, 24 000 total (truncated
if exceeded).

### Inspecting the brain

In the **WebUI**, click **Project Brain** in the sidebar to view the loaded
root file, rules (with glob scopes), commands, and a collapsible rendered
preview — exactly what gets injected into the system prompt.

## MCP

The WebUI **Settings → MCP** tab configures local `stdio` and remote
SSE or streamable HTTP connections. The agent discovers permitted MCP tools
through `discover_capabilities` and calls them using the granted connection.

## Memory

When memory is available, ask the agent to remember a preference or find a
saved note in chat. The memory service keeps entries scoped to their owner.
See [capability discovery](CAPABILITY_DISCOVERY.md) for permission and availability.

## Research and browser

Use `web_search` to find sources and `web_fetch` to read public pages. Use the Browser panel for interactive work. For an already signed-in Mac browser, choose its existing window in the panel. [Browser setup](BROWSER.md)

On macOS, if managed browser credentials need Keychain access, open **Settings → Models**
and choose **Unlock browser credentials**. Complete any macOS prompt there; do not send
passwords in chat. Browser credentials use a separate vault from saved model credentials.
Once access is granted, retry the task. The authorization is held by the running browser
service, so it may need to be granted again after that service restarts.

## Computer use (macOS)

The native Mac helper lets Kageha work with existing app windows. Follow the
[computer helper guide](../crates/kageha-computer/README.md) to install it and
grant macOS permissions. The right panel can preview a selected window and
grant the agent input control.

```text
/computer Open Calculator and compute 8+9. Quote the AX reading.
/computer status
```

WebUI Live is a cinematic stage (Agent | You). It follows the agent's window frames and must not AX-poll while the agent is driving. Click **You** before typing or clicking the preview; switch back to **Agent** so the next turn can operate.

## Remote SSH execution

Configure a remote Linux or macOS host with a pinned Ed25519 host public key in **Settings → Remote VMs**, then select it in the chat execution picker. The agent executes shell commands, uploads, and downloads directly in the pinned remote workspace. See [LINUX_DEPLOYMENT.md](LINUX_DEPLOYMENT.md#connect-an-ssh-destination) for setup details.

## Autonomous tasks (Rust host)

The Rust host runs each chat request as a long autonomous task: the agent plans
in `todo.md`, works in a sandboxed shell and files, repairs its own failures,
and stops only with a verified result, an accepted blocker, or the request
budget used up. How it works: [ARCHITECTURE.md](ARCHITECTURE.md#autonomous-agent-loop-rust-host).

Start it with a project directory, a state directory and an optional bind
address. `KAGEHA_SERVER_TOKEN` must be 32–256 characters of letters, digits,
`-` or `_`:

```bash
export KAGEHA_SERVER_TOKEN=$(openssl rand -hex 32)
kageha-loop serve ~/work/project ~/.kageha/application 127.0.0.1:8081
```

### Task workspace and files

Each chat has its own workspace at `<STATE_DIR>/sessions/<chat>/workspace/`.
It stays after the chat ends.

| Path | What it is |
|---|---|
| `todo.md` | The agent's plan. The agent keeps it current; changes are fed back into its context. |
| `outputs/` | Where deliverables go. |
| `drafts/answer-<n>.md` | Long answers the completion check rejected, kept so nothing is lost. |
| `notes/progress.md` | Summary of completed work, written when a long context is compacted. |
| `agents/<job_id>/` | Workspace of a delegated worker (shared isolation). |
| `.kageha/` | Host state: file manifest, spilled tool output, job logs, shell state, connector socket. |

Every file the agent creates or changes, including files written by shell
commands, is registered as an artifact of the turn with its SHA-256, so you
can open and download it from the chat's artifacts. If a file changes after it
was used as evidence, that evidence no longer counts.

There are no file or workspace size limits. When free disk space drops below
5 GiB, writes and commands stop with `disk_low`, a "Disk space low" event
appears, and the turn waits for you. Free some space, then continue the task.

`write_file` and `edit_file` accept `outputs/a.md` or `workspace/outputs/a.md`
for the same workspace file. `read_file` reads the workspace for
`workspace/<path>`; a plain relative path is read from the project directory
first and from the workspace only if the project has no such file. From `shell`,
always write deliverables under `"$KAGEHA_WORKSPACE/outputs/"` (even after `cd`
moves outside the workspace) so they are registered as chat artifacts and can be
opened in **Files** (`ui` `path`) or embedded in **Canvas**. Use `preview_dir`
or `preview_port` only for live web apps in the **Preview** tab.

### Shell

The agent has one persistent shell per chat (zsh on macOS, bash on Linux).
`cd`, `export` and activated environments carry over between commands, and
after a restart the session comes back in its last directory with its
non-secret exported variables.

- **Sandbox.** Commands can write only to the workspace, the shared
  Toolchain_Cache and a per-chat temp directory. Network access is on. If the
  OS sandbox (`sandbox-exec` or `bwrap`) is missing, shells don't start.
- **Installs need no approval.** `pip install --user`, `uv`, `npm install -g`
  and `cargo install` go into `$KAGEHA_HOME/toolchains` (else
  `~/.kageha/toolchains`), shared by all chats.
- **Long commands.** `timeout_s` defaults to 600 seconds (max 3600). A command
  still running at the timeout keeps running as a background job; the agent
  follows it with `shell_job` (`status`, `output`, `stop`). Background jobs can
  run for 24 hours.
- **No secrets in the shell.** The shell environment is built from a short
  allowlist. Variables named `*_TOKEN`, `*_KEY`, `*_SECRET` and
  `KAGEHA_SERVER_TOKEN` are never present.
- **Using host files.** Give the agent the paths to the input files, including
  paths such as `~/Downloads/clip.mov`. The owning chat can import those files
  together and process the workspace copies. Full access approves the read
  automatically. Ask displays the paths and reason before opening the files.
  If macOS denies the Kageha host access to Downloads, grant it access in
  Privacy & Security or attach the files to the chat.
- **Using a native app.** On a configured Mac, the agent can request keyboard
  and pointer control for the current turn and launch an installed app such as
  Terminal. Ask prompts for approval and Full access authorizes these requests
  automatically. The Computer panel handles macOS consent and lets you take
  over or revoke input.
- **Writing outside the workspace.** If the sandbox blocks a path, the agent
  can ask to re-run that exact command with `escalate: true` and a reason. You
  see an approval request with the command, the working directory, the reason
  and the paths it may write. An approved command runs once in a separate
  sandboxed shell that can also write to your home directory and the system
  temp directories, never `/`. In a chat with Full access, the request is
  approved automatically.

### Scripts that read your connected accounts

Inside the shell, the `kageha` command reads connected accounts through a
local, read-only API with the same access checks as the agent's
`integration_read` tool. It can't send, submit or change anything, and no
connector token is visible to the script.

```bash
kageha gmail search "from:recruiter newer_than:7d"
kageha --json gmail thread <id>
kageha github status
kageha --refresh github path <path>     # bypass the read cache
```

Exit codes: `0` success, `1` the API returned an error, `2` usage error, `3`
the API is unreachable (for example outside a running turn). The agent is told
to write a script whenever a task needs more than 3 similar tool calls.

### Search, reads and large outputs

- `web_search` searches the open web; `news_search` searches news feeds.
  Configure the backend in `~/.kageha/search.yaml` (or the project's
  `.kageha/search.yaml`):

  ```yaml
  backend: auto          # or tavily, brave, ddg
  order: [brave, tavily, ddg]
  ```

  Tavily and Brave need a key in the credential vault (or `TAVILY_API_KEY` /
  `BRAVE_API_KEY`). DuckDuckGo needs none and is the fallback.
- Repeated reads in one request (connector reads, `web_fetch`, `web_search`,
  memory and knowledge lookups) are served from a cache and marked
  `"cached": true`. A changed connector revision always reads again; the agent
  can pass `refresh: true` to force a fresh read.
- Tool output over 32 KB is saved under `.kageha/tool-output/`. The agent sees
  an excerpt and the file path, and reads more with `read_file` and an
  `offset` (28 KB per window) or with the shell.

### Outcomes, blockers and partial results

For work that needs tracked deliverables, the agent can record outcomes:

| Kind | Proven by |
|---|---|
| `answer` | A non-empty final reply. |
| `artifact` | A file in the workspace (`write_file`, `edit_file`, shell, image or audio tools). Use for anything you should be able to keep. |
| `action` | A verified receipt from a browser or computer action. |
| `validation` | A check that passed: a shell command with exit code 0, `remote_exec`, or `browser_validate`. |

Only the Host's own records count as proof; the agent's words never do.

- An outcome no available tool can prove is retained and marked blocked with
  `outcome_unsatisfiable`. It cannot silently disappear from the result. If the
  required capability becomes available on a continued task, the automatic
  capability blocker is cleared so the agent can retry.
- The agent can correct an outcome with `amend_required_outcome` and a reason.
  Outcomes are never removed. If an amendment weakens something you asked for,
  the final answer lists it under **Changed requirements**.
- When an outcome truly can't be done, the agent calls `report_blocker` with a
  category (`missing_access`, `missing_input`, `external_failure`,
  `policy_denied`), a concise reason describing what is missing and what the
  user can do, and references to the failed attempts. The Host
  checks those references against the request journal.
- When everything else is done and the rest is blocked, the turn ends
  **partial**: you get the answer plus a compact **Still unmet** list. Unmet
  outcomes show their IDs and descriptions; blocked outcomes also show their
  reasons. Exact text already present in the answer is not repeated. Full
  blocker reasons are shown so a required next step is not lost.

### When the agent is stuck

The executor sees the failed tool result and any known fix and can change
methods, work on an independent part, or report a concrete blocker. The host
suppresses exhausted operations and enforces the shared call and time budget.
For uncertain submissions it reports the status of the original receipt.

The agent can use `lesson_save` to record a reusable technique or correction
with supporting call IDs. `lesson_retire` records why an owned lesson should
stop being offered. Relevant active lessons are available on future requests.

When authorized Kageha source is available, the agent can reproduce a harness
defect, patch and test in an isolated checkout, and use the project's ordinary
write and handoff permissions to integrate the result. A caller can explicitly
request `review_patch: true` to keep a worker's changes in a local Git worktree
for human review. Descendants inherit that review requirement.

### Restarts and "Continue"

Turns save a checkpoint before each model call, around each tool batch and
after each completion check. When the server restarts, running turns continue
on their own:

- Completed tool results are reused. In-flight reads run again. Actions
  (sends, clicks, submissions, escalated commands) are never sent again; they
  are settled from their receipts, and an action whose result is uncertain
  stops the turn so you can check it.
- A shell command that was running is not re-run. A background job keeps
  going and is picked up again.
- If the credential vault is locked, the turn shows **Waiting for unlock** and
  continues after you unlock it.

If a turn stopped (for example, it hit a provider quota limit, was interrupted,
or was cancelled), switch models, reasoning effort, or harness mode in the
composer if needed and click **Continue** (or **Continue from step N**). Kageha
resumes from the saved checkpoint and budget using your newly selected model and
settings. The button is hidden or replaced by the reason when there is nothing
to resume, such as no checkpoint, an uncertain action, or no budget left.

Helper processes (browser, computer control, runtime service, shell service)
are health-checked every 10 seconds and restarted. A running turn is told when
one restarted, so it observes again before acting. `GET /health` shows each
component's status.

### Models by role

Set role chains per agent in `~/.kageha/agents/<id>.yaml`:

```yaml
model_preferences:
  executor: [gpt-6.3-astra, zai-glm-5.3-flash]   # routine steps
  planner:  [gpt-6.3-astra, zai-glm-5.3]         # planning & synthesis
```

Each role takes one model or a list (up to 8) tried in order. A chat's
`model_roles` overrides the agent per role. Completion uses local evidence without a reviewer call. On
rate limits, 5xx errors, timeouts and connection errors each model is retried
3 times (after 1, 4 and 16 seconds, or the provider's `Retry-After`), then the
next model in the chain is tried and a "Switched model" event appears. Automatic
fallback diversifies across distinct providers and named connections (preferring
known-healthy accounts over repeating the same failing key). See
[AGENTS.md](AGENTS.md).

The WebUI shows execution progress as the turn runs. Upgrading removes the
Acknowledgment role from **Settings → Models** and preserves the saved Default,
Planner, and Worker choices.

### Approvals and "always allow"

By default the agent works without asking inside the workspace and
Toolchain_Cache, for all reads, and for package installs. Sending messages or
email, submitting forms, payments, publishing, account changes and writing
outside the workspace ask first.

On an escalated shell command, a **full** grant also adds the command prefix
(for example `git push`) to `~/.kageha/approvals_allowlist.json`, so later
commands with that prefix run without a prompt. Compound commands (pipes, `;`,
redirections, quotes, variables) are never added. You can also edit the file:

```json
{"action_classes": {"version": 1, "entries": [
  {"class": "external_write", "scope": {"command": "git push"}}
]}}
```

Delegated workers use their parent's allowlist and can't add entries. Today
the allowlist applies to escalated shell commands; other tools use the
existing approval prompts and chat permission profiles.

### Request budget

A request may use up to 5,000 model calls and 24 hours of active time by
default (time waiting for you or offline doesn't count). Change it for new
requests with `POST /api/settings/persistence`:

```json
{"enabled": true, "max_model_calls": 20000, "max_duration_seconds": 259200}
```

Limits: 1–100,000 calls and 1–604,800 seconds (7 days). Goal continuations and
delegated workers share the original request's budget.

### Learning

The host learns from finished requests. Data lives in
`$KAGEHA_HOME/learning.sqlite` (else `~/.kageha/learning.sqlite`).

- **Run journal.** Every request is recorded: tools, commands, failures,
  repairs, escalations, outcomes, model calls, cost and cached tokens.
- **Known fixes.** When a failure was later fixed in the same request (for
  example by installing a missing package), the next matching failure comes
  back with a `known_fix` suggestion.
- **Lessons.** After each request the planner writes up to 5 short lessons.
  A lesson is used only once a run with a verified result supports it, or two
  separate requests do. After 10 uses, a lesson whose requests verify less
  often than similar requests without it (at least 10 in the last 90 days) is
  retired.
- **Learned skills.** A script that produced a verified result can become a
  skill (`SKILL.md`, the script and `test.sh`). It is installed only if its
  test passes in a fresh sandboxed workspace. You see a "Learned a skill"
  event, and learned skills appear in the skills list, where you can disable
  or delete them. A skill that succeeds fewer than 6 times in its last 10 uses
  is marked degraded and its previous version is used.
- **What the agent sees.** At the start of a request, up to 4 KB of relevant
  lessons and skills are added to its context, labelled as data from earlier
  runs, not instructions. Lessons can't change approvals, tool permissions or
  safety rules.
- **No secrets.** Lessons and skills containing a credential-vault value or a
  secret-like string are dropped; journal entries are redacted.
- **Metrics.** `GET /api/learning/metrics?weeks=12&task_type=<slug>` reports
  per task type and week: requests, verified rate, mean model calls, mean cost
  and mean cached tokens.

### Watching a run

Turns keep running when the browser tab or stream disconnects. To catch up,
read missed events:

```bash
curl -H "Authorization: Bearer $KAGEHA_SERVER_TOKEN" \
  "http://127.0.0.1:8081/api/sessions/<chat>/events?after=<last_sequence>"
```

The reply has `events`, `next_after`, `has_more` and the current `turn` with
its status. Notable events: `completion_check`, `outcome_rejected`,
`outcome_amended`, `outcome_blocked`, `escalation`, `recovery`,
`component_restarted`, `component_degraded`, `model_fallback`,
`skill_learned`, `skill_degraded`, `disk_low` and `waiting_for_unlock`.

In the WebUI, the Activity panel's Overview tab shows the live `todo.md`, a chip
for the current ladder step while the agent is stuck (Repair, Change method,
Stronger model, Replan, Conclude), and the workspace file tree, where each file
has Open and Download actions (`GET /api/sessions/<chat>/workspace/tree`, `/plan` and `/file?path=<path>`).
Settings → Skills marks learned and degraded skills and has Disable and Delete for each skill.

### Environment variables (Rust host)

| Variable | Meaning |
|----------|---------|
| `KAGEHA_SERVER_TOKEN` | Required API token for `kageha-loop serve` (32–256 characters). |
| `KAGEHA_HOME` | Kageha home (default `~/.kageha`): `toolchains/`, `learning.sqlite`, `approvals_allowlist.json`, `search.yaml`. |
| `KAGEHA_SHELL_SERVICE` | `inprocess` (default) runs shells in the server. `process` runs `kageha-shell-service` under the Supervisor so shells and jobs survive a server restart. |
| `KAGEHA_SHELL_SERVICE_BIN` | Path of `kageha-shell-service` (default: next to the server binary). |
| `KAGEHA_SHELL_SERVICE_SOCKET` | Socket of the shell service (default: in the state directory). |
| `KAGEHA_WEB_SEARCH` | Force the `web_search` backend (`tavily`, `brave`, `ddg`, `auto`). |
| `KAGEHA_WEB_SEARCH_ORDER` | Comma-separated backend order for `auto`. |
| `TAVILY_API_KEY`, `BRAVE_API_KEY` | Search keys when they aren't in the credential vault. |
| `KAGEHA_SKIP_API_SHIM=1` | Build-time: leave the `kageha` CLI shim out (for cross-compiling). |

Inside agent shells, `KAGEHA_WORKSPACE` is the workspace root and
`KAGEHA_API_SOCKET` is the connector API socket.

## Common recipes

**Plan then build**

```text
/plan
Research X and draft a one-page brief in artifacts/brief.md
```

Then edit the plan if needed and `/build` in the **same** chat/session.

**Goal execute-now**

```text
/goal
Create artifacts/hello.txt containing exactly: hi
```

## Budgets and safety

Planning uses the model router's provider deadlines and retries. If a required
phase plan cannot be produced, the task reports a planning failure before
execution begins; it does not replace the plan with a one-step placeholder.

For the Rust host's request budget, approvals and variables, see
[Request budget](#request-budget), [Approvals and "always allow"](#approvals-and-always-allow)
and [Environment variables (Rust host)](#environment-variables-rust-host).

## CLI cheat sheet

| Command | Purpose |
|---------|---------|
| `./start` | Start the unpacked release |
| `./start token` | Retrieve the local sign-in token |
| `bin/kageha doctor` | Check the installed binaries and resources |
| `bin/kageha --help` | See launcher arguments and resource overrides |
| `bin/kageha migrate …` | Import supported history and workspace data. [Migration guide](MIGRATION.md) |

## Development

```sh
scripts/qualify_core.sh
scripts/qualify.sh
```

The core check runs the Rust source-boundary audit and focused runtime tests.
Full qualification also checks the frontend, component integration, and
installed composition. Pass a positive run count to `scripts/qualify.sh`
to repeat the sequence.

[Architecture](ARCHITECTURE.md) · [Import legacy data](MIGRATION.md)
