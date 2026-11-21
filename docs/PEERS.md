# Kageha Agent Network

Peer discovery and pairing are opt-in. The peer gateway binds to `127.0.0.1`
by default and does not expose the existing App Server.

```bash
uv run kageha peers status
uv run kageha peers serve --host 127.0.0.1 --port 8790
uv run kageha peers discover
uv run kageha peers list
uv run kageha peers invite --hours 24
uv run kageha peers connect --url https://reachable-host:8790
uv run kageha peers connect --invite 'kageha-peer:v1:...'
uv run kageha peers pair --url http://127.0.0.1:8790
uv run kageha peers rotate-identity  # invalidates existing peer trust

# Or start it alongside the WebUI (disabled by default)
uv run kageha webui --peer-gateway --peer-port 8790
```

Pairing is a two-sided confirmation. The initiator's `pair` output contains
the request ID and code; approve that request on the target agent, then approve
the same request and code on the initiator:

```bash
# on the target
uv run kageha peers approve REQUEST_ID --code 123456

# back on the initiator
uv run kageha peers approve REQUEST_ID --code 123456
```

The WebUI exposes the same workflow under **Resources → Agent Network**:
select **Pair**, choose scopes, compare fingerprints/codes, and approve on
both agents. Trusted peers expose permission editing, block, and revoke actions.

Pairing approvals and declines are owner actions performed through the local
CLI or WebUI management API. The public peer gateway rejects
`POST /peer/pair/confirm` with HTTP 403: knowing a request's verification code
does not authorize the requester to approve on the provider owner's behalf.

Discovery only records public metadata. Pairing requires a short-lived request,
a matching verification code, and confirmation by both agents. A trusted peer
starts with `discover`; `delegate_with_approval` and `delegate` are explicit
permission scopes. `block` prevents access temporarily and `revoke` removes
trust so a new pairing is required. `POST /api/peers/{peer_id}/unblock` (the
**Unblock** button in the WebUI) undoes a temporary block and returns the peer
to `unknown`, ready to be paired with again; it only applies to `blocked` —
`revoke` is deliberately permanent, and a fresh pairing already re-establishes
trust for a revoked peer without needing an explicit undo.

The requester's own confirmation is not sufficient on its own to establish
trust: `confirm_pairing` cross-checks the target's `/peer/pair/status` before
committing local trust, so a pairing request the target explicitly declined
cannot be turned into a false "trusted" state by the requester alone. This
check is best-effort — if the target is unreachable it does not block a
legitimate approval — and it sends nothing beyond the `request_id` already
exchanged during the handshake.

To expose a gateway on a LAN, explicitly set
`KAGEHA_PEER_GATEWAY_ENABLED=1`, bind to the intended interface, configure
`--tls-cert` and `--tls-key`, and configure the firewall. For stronger transport
identity, also provide `--tls-client-ca` to require mutual TLS certificates.
Signed request authentication and peer permissions remain required even with
mTLS. Do not put model keys, tool credentials, or private identity
files in a public Agent Card. Identity state is stored under
`$KAGEHA_HOME/peers` with restrictive permissions.

Peer hardening layers use secure defaults and can be disabled independently for
compatibility testing or an existing gateway integration:

* `KAGEHA_PEER_REPLAY_PROTECTION=0` disables persisted nonce replay checks.
* `KAGEHA_PEER_AUDIT_CHAIN=0` writes ordinary audit records without hash links.
* `KAGEHA_PEER_GRANT_LIMITS=0` disables manifest maximum-limit enforcement.
* `KAGEHA_PEER_STRICT_AUTHZ=0` relaxes provider/actor binding checks.

These switches reduce security and should only be used in controlled
development or migration environments.

The gateway applies a per-source request budget of 120 requests per minute by
default. Set `KAGEHA_PEER_RATE_LIMIT=0` to disable it, or set a positive integer
to choose another budget. Run `kageha peers rotate-identity` after suspected
key exposure; it invalidates local peer trust and requires fresh pairing.

The WebUI peer gateway is never started unless `--peer-gateway` is supplied.
Use `--peer-mdns` only on a network where discovery is intended.

## Local discovery

`kageha peers discover` and **Discover** in the WebUI combine two sources:

* **Same-machine presence.** A running gateway writes `$TMPDIR/kageha-peer-presence/<agent_id>.json`
  (refreshing while the process is alive). Two loopback gateways on one Mac find
  each other this way. They must use different `$KAGEHA_HOME` values or they
  share one identity.
* **mDNS pointer.** `--mdns` / `--peer-mdns` advertises `id`, a fingerprint
  prefix, and `/.well-known/agent-card.json` — not the full Agent Card. The
  discoverer fetches the card over HTTP(S) from the advertised addresses.
  Loopback binds advertise `127.0.0.1`; LAN binds advertise real interface IPs.

Discovery skips the local agent. Unreachable peers are marked `offline` after a
`/peer/health` probe. Offline peers are omitted from live capability routing.

## Remote connect

There is no hosted relay. The **provider** must be reachable from the
requester (public HTTPS, port-forward, or a mesh such as Tailscale). After
that, local and remote peers use the same pair → grant → delegate path.

```bash
# on the reachable provider
uv run kageha peers invite --hours 24

# on the requester
uv run kageha peers connect --invite 'kageha-peer:v1:...'
# or
uv run kageha peers connect --url https://provider.example:8790
```

The invite is a signed, expiring token (`kageha-peer:v1:`) that carries the
Agent Card URL, public key, and fingerprint. `connect` verifies the invite,
probes `/peer/health`, records the card, and starts pairing. The WebUI
**Add remote peer** field accepts the same URL or invite; **Copy invite**
issues a token for this agent.

## Runtime delegation

Use the paired peer’s **Ask** and permission controls in the WebUI. The provider authorizes and executes the scoped request, and the originating chat keeps the result. A trusted connection, the `delegate_with_approval` scope, and a grant for the requested action determine access.

A denial here names the actual missing precondition instead of one generic
message: pairing with an unknown peer first, waiting for trust if the peer is
still `pending`, or opening **Permissions** for a peer that is trusted but was
never granted `delegate_with_approval` — the default the **Pair** dialog
requests today includes it, but a peer paired before this default changed, or
one whose permissions were edited down to just `discover`, still needs it
granted explicitly before Ask or a skill request will work.

## Knowledge sharing

Providers can opt into a read-only "how did you solve X" capability with
`KAGEHA_PEER_KNOWLEDGE_ENABLED=1`. This publishes `knowledge.query`, which
answers a natural-language question with up to `top_k` (default 5, max 10)
lessons drawn only from the provider's own verified-successful task episodes
(task + summary). It never returns raw memory rows, user instructions, or
preferences — those stay local to the provider. Off by default, like
`compute.cpu` and the media capabilities, because episodic history is
personal.

Requesters can still manage this by hand — `peer_request_grant` for
`capability_id="knowledge.query"` with the `knowledge.read` permission, wait
with `peer_wait_grant`, then call `peer_query_knowledge` with explicit
`grant_ids` — but the common path below does this automatically.

Neither the agent nor the user needs to orchestrate that by hand for the
common case. The agent tool `peer_query_knowledge(peer_id, query, top_k=5)`
reuses an active `knowledge.query` grant for that peer if one exists,
otherwise it requests one and waits (bounded by `grant_wait_seconds`, default
30s) for the peer owner's approval before asking. If approval does not arrive
in time it returns `status: "timeout"` rather than an error, so the agent can
tell the user approval is still pending instead of retrying immediately. If
the owner approves shortly after that window closes, the grant does not stay
stranded: the next call to `peer_query_knowledge` for the same peer finds and
resyncs that now-approved grant automatically rather than requesting a
redundant new one, since `knowledge.query` grants are reusable across
sessions in the first place.

The same flow is one click in the WebUI: a trusted peer that advertises
`knowledge.query` gets an **Ask** button on its card under
**Resources -> Agent Network**. Typing a question there calls
`POST /api/peers/ask-knowledge`, which runs the same reuse-or-request logic
server-side and shows the returned lessons, or a clear "peer has not approved
yet" message on timeout, directly in the dialog.

## Skill sharing

Providers can opt into handing a peer-shareable skill's actual code to a
trusted peer with `KAGEHA_PEER_SKILL_EXPORT_ENABLED=1`. This publishes
`skill.export`. Unlike every other capability in this document, it transfers
real code the requester's own agent will later run under its own tool
access — so it has stricter defaults than `knowledge.query` at every layer:

* **Two independent eligibility gates**, both required, checked at export
  time and enforced again if you try to enable sharing from the UI:
  * the skill author opted in explicitly — `metadata.peer_shareable: true`
    in the skill's `SKILL.md` frontmatter. Nothing is shareable by default.
  * the skill's own `allowed-tools` excludes `bash`, `shell`,
    `run_terminal_cmd`, `browser_open`, `computer_use`, `network.access`,
    `web_fetch`, and `web_search`. A skill that expects shell or browser
    access would hand real capability to whatever the importer's agent
    already has, not just text — so it is never exportable, regardless of
    the `peer_shareable` flag.
* **No grant reuse, ever.** `knowledge.query` reuses an active grant
  automatically after the first approval; `skill.export` requests a fresh
  grant and a fresh approval every single time, because it moves code, not a
  bounded query result.
* **Resumable, not restartable, on timeout.** If the owner approves a moment
  after the requester's wait window closes, the requester is not left with a
  stranded approval and no way to use it. `peer_export_skill` /
  `POST /api/peers/export-skill` return a `grant_id` on timeout; passing that
  same `grant_id` back in as `pending_grant_id` resumes waiting on the grant
  that request already created, instead of requesting a brand-new one. This
  is narrower than grant reuse: it only ever revisits a grant *this same
  export intent* created, never an older, unrelated one — the "no reuse"
  guarantee above still holds across separate export requests. The WebUI
  surfaces this as a **Try again** button once a request times out, and
  disables starting a new request until you either retry or close the dialog.
* **Mandatory preview before install, enforced at the tool boundary, not
  just by instruction.** `peer_export_skill` never returns the skill body to
  the requester as something that can be installed directly — it returns a
  `bundle_id` plus a preview (name, description, declared tools, body text).
  Installing is a second, separate tool call, `peer_install_skill_bundle`,
  which only accepts a `bundle_id` a prior `peer_export_skill` call actually
  returned, and that ID is single-use.

Mark a skill shareable in the WebUI under **Resources -> Skills**: each
non-bundled skill card has an **Allow peer sharing** button, disabled with
the specific blocking reason shown if the skill's `allowed-tools` includes
anything unsafe. This edits the skill's `SKILL.md` frontmatter in place —
the body text is untouched.

Agents discover what a peer offers via `peer_capabilities`, which returns
each trusted peer's `capabilities` (e.g. `skill.export`) alongside a
`skills` list of peer-shareable skill names — the same names advertised on
the peer's public Agent Card. An agent does not need to be told a skill name
in advance; it can call `peer_capabilities`, see what a peer has, and decide
whether requesting one helps the current task. This is what makes
skill-sharing agent-to-agent rather than human-must-name-it-first: one agent
can notice it lacks a capability, find a trusted peer that has a matching
skill, request it, and — once the human has reviewed and approved the
one-time install — use it going forward without further back-and-forth.

The same request -> preview -> install flow is available in the WebUI: a
trusted peer's shareable skills appear as buttons on its card under
**Resources -> Agent Network**. Clicking one, or typing a skill name
directly, opens a dialog that calls `POST /api/peers/export-skill`, shows
the returned preview, and only calls `POST /api/peers/install-skill-bundle`
after you click **Install**. Every export and install still appears in the
**Collaboration tasks** panel, labeled `skill.export: <name>`, so there is a
durable, inspectable record of every skill transfer on both sides —
`capabilities.tasks()` persists it the same way any other collaboration task
is persisted, independent of whether the WebUI happens to be open when it
runs.

Providers can opt into standard media capabilities with
`KAGEHA_PEER_MEDIA_ENABLED=1`. This publishes and registers:

* `media.image.generate` — Gemini Nano Banana, falling back to Fal
* `media.video.generate` — Fal text-to-video
* `media.audio.tts` — Gemini TTS
* `media.image.edit` — Gemini Nano Banana with explicit base64 reference input
* `media.audio.transcribe` — OpenAI Whisper or Gemini STT
* `media.pipeline` — bounded multi-step media workflows returning multiple artifacts;
  later steps may use `input_from_step` for image/edit/video inputs or
  `text_from_step` for TTS inputs

Media handlers accept either a natural-language prompt for simple generation or
the documented JSON form for advanced options. Outputs are returned as
content-addressed task artifacts, provider credentials stay local to the
provider, and prompt/text, duration, and output-size limits are enforced by
the capability grants.

Public gateway routes:

* `GET /.well-known/agent-card.json`
* `GET /peer/health`
* `POST /peer/pair/request`
* `POST /peer/pair/status` — the requester's side of the decline
  cross-check above; reports only whether one `request_id` was declined or
  confirmed, never the full peer record.
* `POST /peer/auth/verify`

## Capability and collaboration model

Agents may publish capability manifests such as `skill.invoke`, `compute.cpu`,
or `artifact.create`. A manifest describes schemas, required permissions, and
limits; it does not grant access. A requester must receive an expiring grant
before creating a collaboration task. Grants are tied to both requester and
provider IDs and can be revoked independently of peer trust.

Tasks receive an isolated workspace ID for future scratchpad and artifact
exchange. The workspace is task-scoped; it is not access to the provider's
filesystem or credentials.

WebUI management endpoints expose capability manifests, grants, and task state
under `/api/peers/capabilities`, `/api/peers/grants`, and `/api/peers/tasks`.
Execution and artifact transfer remain separate phases and must enforce the
grant again at the execution boundary.

Task scratchpad endpoints are task-scoped:

* `GET /api/peers/tasks/{task_id}/scratchpad`
* `POST /api/peers/tasks/{task_id}/scratchpad`

Writes use an `expected_version` and fail on conflicts. This prevents one
agent from silently overwriting another agent's note; later collaboration
layers can add claims, locks, and artifact manifests on the same event stream.

## Provider execution

Provider code must explicitly register an executor for a capability. Remote
task submission never turns an objective into shell or Python execution. The
broker verifies the active grant, provider ownership, task authorization, and
expiry before invoking a registered handler. Handlers are responsible for
using Kageha's existing sandbox and observing cooperative cancellation.

The peer gateway supports:

* `POST /peer/tasks`
* `GET /peer/tasks/{task_id}`
* `POST /peer/tasks/{task_id}/status`
* `POST /peer/tasks/{task_id}/cancel`
* `GET/POST /peer/tasks/{task_id}/artifacts`
* `GET /peer/tasks/{task_id}/artifacts/{artifact_id}`
* `GET/POST /peer/tasks/{task_id}/scratchpad`

The `/a2a` adapter accepts JSON-RPC methods `message/send` (and the Kageha
legacy alias `tasks/send`), `tasks/get`, and `tasks/cancel`. Standard message
text is mapped into a task objective and responses use an A2A-style task
envelope. It retains the same grant, delegation-scope, and signed-
authentication checks; it is not permission to bypass Kageha's provider
broker.

Remote Agent Cards may also be added manually to the local registry. Registry
entries require an absolute HTTP(S) endpoint, a 32-byte Ed25519 public key,
and a matching SHA-256 fingerprint. Entries expire automatically and are
metadata only until the normal pairing flow establishes trust.

Task outputs are content-addressed and checked by SHA-256. Unregistered
capabilities are rejected rather than executed.
