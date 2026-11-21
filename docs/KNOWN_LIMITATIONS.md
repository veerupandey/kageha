# Known limitations and operational evidence

This record preserves unresolved findings from the investigations available at
`edeebd9f`. Historical test counts and deployments do not certify the current
build. Use the maintained setup guides and component READMEs for current behavior.
Task procedures belong in skills; optional integrations belong in plugins.

## Browser identity and application evidence

- Private Chromium, embedded profiles and personal browsers have separate cookie
  stores. Attaching a profile does not establish website sign-in. Reconnect the
  selected profile rather than substituting another browser. See [Browser](BROWSER.md).
- The historical Instagram preview mismatch was diagnosed at the mechanism level;
  its original transition could not be reconstructed from the available logs.
  Temporary Chromium fixtures did not establish live Instagram or SSH acceptance.
- Preview, selected tab and input must share the current binding. Reload matched
  frontend/backend versions after deployment; old frames cannot authorize input.
- An input-delivery receipt proves delivery, not application acceptance. Two
  historical Workday results retained site confirmation but lacked formal linkage
  because their original documents had been replaced. Do not resubmit to repair proof.
- Missing personal answers, validation errors, closed jobs, locked credentials,
  CAPTCHAs and unsupported authentication can require a real user handoff.
- Check pending questions and active calls before diagnosing an idle model.
  A delivered click without a verified postcondition is not objective progress.

## Artifacts, delegation and retrieval

- Provider success or an existing ZIP does not prove spelling, dimensions, source
  photo fidelity or claims. Review every exported artifact against the shared brief;
  vision opinion and color counts alone do not establish pixel provenance.
- Dependency results do not grant filesystem access. Child artifacts may require
  explicit publication or copying; large handoffs need bounded previews/references.
- Historical carousel tests covered dependency handoff and partial failures, not
  live model quality or comparative performance. Retrieval changes need measured
  recall, irrelevant-result rates, latency and embedding costs before adoption.
- Files without a recorded producing-turn checksum cannot be certified by the
  current bytes at the same path. The cleanup audit recorded 166 historical files
  as unavailable because their original versions could not be verified.

## Accounts, callbacks and delivery

- OAuth identity and a healthy host do not prove provider read/write access.
  Reconnect the affected account and verify the needed permission. The last cleanup
  inventory found Personal Gmail and both workspaces' Calendar/Drive grants needing
  reconnection; this is historical evidence, not a current account status check.
- The cleanup audit did not verify Shopify-side webhook registration. Its ngrok
  callback diagnostics encountered a fresh-browser interstitial; an earlier saved
  callback hostname was unreachable. Qualify actual public routes per deployment.
- Loopback OAuth requires a browser able to reach the backend's callback listener.
  Phone and remote SSH setup needs a supported reachable callback and persistent keys.
  See [Plugin connections](PLUGIN_CONNECTIONS.md) and [Linux deployment](LINUX_DEPLOYMENT.md).
- Preserve original account, workspace, thread, revision and file digest through
  delivery/recovery. A lost acknowledgement must be reconciled before another send.
  Saved uncertain or erased receipts remain meaningful even after code is trimmed.
- Shared-token hosting is a single-operator boundary; record namespaces alone do
  not provide identity or authorization for an untrusted multi-user deployment.

## Component and platform boundaries

- The component report demonstrated extraction slices, not complete standalone
  parity or universal live replacement. Runtime/model/tool/policy replacement,
  cross-host authority transfer and broader adapter parity required further work.
  Requalify these claims against the current composition before advertising them.
- Historical memory replacement used bounded 32 MiB snapshots. Paged export,
  broader knowledge/peer behavior and semantic/graph quality remained release work;
  later implementation must supply its own evidence before lifting these limits.
- SSH execution needs OpenSSH and the declared remote POSIX utilities. Portable
  remote containment checks do not resist a concurrently hostile filesystem.
  See the [execution library limits](../crates/kageha-execution/README.md).
- Worktree cleanup requires external writers to be quiescent; Git working contexts
  are not OS sandboxes. Consult the [workspace library](../crates/kageha-workspace/README.md)
  for current lifecycle support and its remaining hosting/replacement boundaries.
- Native Mac permissions/window tests, Linux/X11, and remote SSH need their
  own environments. Synthetic providers or non-native adapters do not qualify them.
- The cleanup audit's serial Mac browser trials passed, while an earlier parallel
  comparison lost tabs and reached deadlines. Do not infer concurrency parity.

## Validation and provenance

The controller report qualified declared synthetic flows and specific real-model
runs, not arbitrary websites, account recovery or unknown answers. The reliability
repair left a multi-hour Mac/server provider/browser soak unverified. An unmocked
provider test was excluded, and socket-restricted tests required another environment.
The application audit also recorded an older backend replacing a repaired build:
confirm the running capability/recovery version, not merely build or health success.

The source reports remain retrievable with `git show edeebd9f:docs/<filename>`:

| Historical source | Evidence retained here |
| --- | --- |
| `CLEANUP_AUDIT.md` | Account/callback gaps, checksum history, platform and concurrency limits |
| `HARNESS_APPLICATION_RELIABILITY.md` | Workday proof provenance, idle diagnosis, deployed-build mismatch |
| `BROWSER_SYNC_INVESTIGATION.md` | Profile/binding mismatch, incomplete live rollout evidence |
| `RUST_WORKFLOW_CONTROLLER_VALIDATION.md` | Declared-flow acceptance and legitimate human handoffs |
| `CAROUSEL_HARNESS_REVIEW.md` | Artifact review, dependency access and retrieval measurement |
| `harness-reliability-repair.md` | Long-run/provider/GUI validation limits and socket restrictions |
| `REPLACEABLE_RUST_COMPONENTS.md` | Partial extraction/replacement parity and migration limits |
| `REMOTE_EXECUTION.md` | Superseded Python design; current setup is Linux deployment |
| `PLUGIN_CONNECTIONS_RESEARCH.md` | Design rationale folded into the maintained plugin guide |
