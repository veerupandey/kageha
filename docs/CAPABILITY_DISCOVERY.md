# Capability discovery and the tool admission rule

## How the agent reaches capabilities

The tool list is built once per turn and sorted by name. Every model step in
the turn sends the same definitions, which keeps the prompt-cache prefix
stable (Requirement 11.4). A tool that is not allowed at a given step, such as
during wrap-up or the `Conclude` step, stays in the list. Calls to it return
`tool_unavailable_now`.

Capabilities that change while a chat runs are reached through fixed tools:

- **MCP tools** are called with `mcp_call(server, tool, arguments)`. A tool the
  server config tags as read-only is treated as a cacheable read. Any other MCP
  tool is treated as an action that proves nothing and is never cached.
- **Skills** are read with `skill_read`. `load_skill` remains as an alias for
  old checkpoints and transcripts.

`discover_capabilities` finds eligible tools, integrations, skills, and optional
plugin catalog metadata by query. Each result has an `id`, `name`, `kind` and
`description`. Callable results also have a `call` field:

- built-in tools: call it directly, it is already in the tool list;
- MCP tools: call `mcp_call` with the given `server` and `tool`, and arguments
  that match the returned `parameters` schema;
- skills: call `skill_read` with the skill name;
- native integrations: `ready` means this agent has a connected read grant;
  `unavailable` gives a settings next step, not an executable operation;
- configured MCP integrations: only enabled servers not marked disconnected,
  with eligible tools, are shown. Their `configured` status is not a live
  connectivity check; search their server and operation to obtain the call schema;
- plugins: catalog-only entries are not callable. For an official package,
  `plugin_preview` inspects a commit-pinned snapshot and reports supported and
  unsupported components. `plugin_install` installs that exact preview under
  the host's policy. Installed, eligible skills and commands are available
  through `skill_read`, and eligible plugin specialists through `agent_spawn`.
  App bindings require their own account connection and agent grant. Imported
  MCP configurations remain disabled until separately connected and enabled.
  The local main agent can use `plugin_connection` to check the status of an
  installed plugin's MCP server and request activation of a supported,
  already-authorized HTTPS OAuth connection under the host's policy. For an app
  without a native binding, `plugin_app_bridge` finds connected MCP candidates
  and can link selected tools under policy. A candidate is not proof of
  compatibility; the agent must assess its operations against the task.

### Import a standalone skill

In a local chat with the default agent, ask Kageha to find a standalone skill
or share its GitHub, skills.sh, or public `SKILL.md` link. The agent can search
with `skill_search` and inspect one package with `skill_preview`. Preview shows
the source, the package digest, and its files and helper runtimes. A GitHub
preview uses an immutable commit. `skill_install` asks you to approve that
exact snapshot, then imports it into the existing skill registry. You can
inspect the result with `skill_status` and manage the installed skill in
Settings. For a local folder, enter its absolute path directly in Skills settings.

### Discovery limits and plugin catalogs

Capability discovery never adds tools to the list or activates them for a later call.
It is limited to 12 calls per turn and returns up to 5 results per call. This
allows a task to discover several independent capabilities and refine a search
that returned no matches. It does not grant permissions or silently connect a
service. The optional `KAGEHA_PLUGIN_CATALOG_FILE` environment variable can
point to an operator-maintained absolute-path JSON array (or `{ "plugins": [...] }`) of
objects with `name`, `description`, and optional HTTPS `source`. The host reads
only bounded metadata; catalog discovery does not run commands, install
packages, or assert that entries are installed. Source URLs cannot contain
credentials, query strings, or fragments. Without an override, a `kind: plugin`
search fetches bounded metadata from the [OpenAI plugin catalog](https://github.com/openai/plugins/blob/main/.agents/plugins/marketplace.json)
with a five-second deadline and cancellation support. Other discovery queries
do not make that network request and report `plugin_catalog_status: not_checked`.
Network or parsing failures report `unavailable`, not an empty available
catalog. Catalog presence does not imply that Kageha supports every component.
The installer imports validated skills, commands, specialist profiles, supported
hooks, and simple HTTPS or sandboxed stdio MCP configurations. Commands become
namespaced workflow skills; specialists inherit the invoking agent's policy.
Hooks are installed disabled and must be explicitly enabled; hook execution is
still subject to the existing approval policy. Preview shows the hook handlers,
stdio commands and arguments, and installation does not execute them.
The hook adapter supports bounded inline command and HTTPS handlers in the
standard event/handler format, as well as pinned package scripts and resources.
Plugin command hooks receive the event JSON on stdin and in `KAGEHA_HOOK_PAYLOAD`.
Literal matcher alternatives such as `Write|Edit` map to native tools, and
bounded regular-expression matchers are supported for plugin hooks. Reviewed
UTF-8 resources are materialized in a private temporary plugin root for execution;
their contents and commands are visible in the preview. Stop hooks can reject a
candidate and supply lower-trust feedback for a continuation; a rejected answer
is not published if continuation fails or exhausts its budget. SessionEnd runs
on explicit session close or archive. Close runs asynchronously, exposes pending
approvals, and records its hook receipts before a session is marked closed or
archived. Active turns must finish or be stopped before archiving. Reopening
permits new turns. Deletion requires closing first when
SessionEnd hooks are active. Remote and delegated sessions with active SessionEnd
hooks cannot currently be closed through this lifecycle. SessionStart still runs per turn rather than once
per session. Asynchronous handlers other than SessionEnd, persistent plugin data, and
unsupported event types are reported in the preview. Plugin Stop hooks may use
a timeout up to 900 seconds; other hooks remain capped at 120 seconds. Hook
execution follows the existing project-hook policy and is not OS-sandboxed.

The official Gmail, GitHub, Google Calendar and Google Drive app identifiers can
bind to native read-only integrations. Drive access is limited to file metadata.
These bindings do not create a grant or connect an account; the user connects the
integration and grants the agent access in Settings. Other app identities can be
associated with selected tools of an independently configured MCP connection in
Settings → Extensions → Plugins. The mapping is pinned to the reviewed plugin
package and server configuration; it does not grant or restrict access to that
server, and it becomes stale when the server changes. Discovery reports only
associated tools that are currently eligible under the agent's policy. An app
without a compatible configured connection remains unavailable.

Supported HTTP MCP OAuth configurations use a browser consent handoff with PKCE
and a loopback callback. Tokens are held in the credential vault and do not
appear in model tool results. GitHub's MCP and authorization origins are trusted
by default. An operator may add other public HTTPS origins through the
comma-separated `KAGEHA_MCP_OAUTH_TRUSTED_ORIGINS` setting; both the resource
and authorization issuer origins must be trusted. A connection is only enabled
after authorization. Unsupported transports and component formats are reported
in the preview. Connect can discover protected-resource metadata through a
Bearer 401 challenge or the well-known endpoint. For a server that supports
dynamic registration, Connect can register a public client or a confidential
client using `client_secret_post`, `client_secret_basic`, or JWT client
authentication. The operator may also provision `client_secret_jwt` (HS256),
`private_key_jwt` (EdDSA, ES256 or RS256), or an mTLS client identity in
Settings → Extensions → Connections. Private credentials are stored in the
vault; the provider must have the corresponding public key or certificate.
mTLS uses the provider's trusted token endpoint alias and presents the same
certificate for certificate-bound MCP requests. Rotating a credential revokes
the local grant and requires reconnection. If the issuer supports client ID metadata documents, the operator may set
`KAGEHA_MCP_OAUTH_CLIENT_METADATA_URL` to a trusted HTTPS document matching the
configured callback. The host validates the document before using it;
an HTTP server without an OAuth declaration remains anonymous until Connect is
chosen. Registration uses a durable receipt, so an uncertain result is not
automatically repeated. Remote registration management and some JWT algorithms
are not supported.
Installation is limited to official catalog packages. A durable in-progress
record allows the same approved snapshot to be resumed after interruption.
Matching is exact name first, then BM25 over name, description and parameter
descriptions. Common mail synonyms and selected plural forms are normalized;
action verbs remain distinct. When the BM25 match is weak, builds with the `zvec` feature and
`KAGEHA_LOCAL_SEMANTIC_MEMORY=1` try a semantic ranking and fall back to BM25
if it fails.

Code: `crates/kageha-loop/src/ui_tools.rs` (`discover_capabilities`,
`callable`), `crates/kageha-loop/src/ui_discovery.rs` (ranking) and
`crates/kageha-loop/src/tool_list_tests.rs`.

## Tool admission rule

New capability comes from code the agent writes, not from new built-in tools
(Requirement 1.5). A small, stable tool list keeps prompt caching effective
and leaves the model fewer near-duplicate choices.

### Core tool set

From design section 4:

- `shell` and `shell_job`;
- `read_file`, `write_file`, `edit_file` and `list_workspace_files`;
- `web_search` (general web search) and `news_search` (news feeds);
- `web_fetch`, the browser tools, `integration_read`, `ask_human` and
  `agent_spawn`, plus `agent_wait_any` and the agent status and cancel tools;
- `record_required_outcomes`, `amend_required_outcome`,
  `record_outcome_evidence` and `report_blocker`;
- the memory tools, `skill_read` and `mcp_call`.

Scripts in the Task_Workspace will read granted connectors (Gmail, GitHub and
others) through the `kageha` CLI and the local connector API, with the same
access checks as `integration_read` (design section 3; in progress as task 11).

### The rule

A new built-in tool is accepted only if the core tools plus a script cannot
produce the same result. Convenience, speed of a single call, or a nicer
argument shape are not reasons on their own. If the gap is a missing
package or runtime, the agent installs it into the Toolchain_Cache. If the
gap is a repeated procedure, it becomes a skill.

### Checklist for proposing a tool

State which of these applies, and why a script in the shell cannot do it:

- **Host-owned authority or receipts.** The effect must be recorded by the
  Host with a receipt it can look up after a restart, so it is never re-sent
  when its outcome is uncertain.
- **Credentials the shell must not see.** The call needs tokens or secrets.
  The shell environment has them removed, and the local connector API is
  read-only.
- **UI or approval integration.** The call needs an approval prompt, a
  question to the user, or a live UI surface.
- **Evidence the Host must verify.** The result has to prove a Required_Outcome,
  and the Host must check that proof itself instead of trusting script output.

If none applies, write a script or a skill instead.

### CapabilitySpec entry

Every accepted tool needs an entry in `CAPABILITIES` in
`crates/kageha-loop/src/ui_tools.rs`. The model never sees this metadata.

| Field | Meaning |
|---|---|
| `effect` | `Read` (no state change, safe to re-dispatch), `Workspace` (changes Task_Workspace files), `Action` (changes outside state or Host state that must not be replayed) or `Validation` (returns pass/fail without changing state). |
| `proves` | The outcome kinds a successful call can prove: `artifact`, `action` or `validation`. `answer` belongs to every turn, never to a tool. |
| `cacheable` | Whether the read cache may serve the call. Only `Read` tools can be cacheable. Live observations and workspace listings are not. |

The `every_catalog_tool_has_a_capability_spec` test fails if any tool in the
catalog has no entry or if an entry is duplicated.
`capability_registry_follows_the_design_mapping` checks the `effect`,
`proves` and `cacheable` values against design section 4. A tool without an
entry falls back to `UNKNOWN_CAPABILITY`: an action that proves nothing and is
never cached.
