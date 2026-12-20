# Known limitations

This guide summarizes current operational boundaries for self-hosted Kageha deployments.

## Browser & human handoff

- **Isolated browser profiles.** Headless, private, and signed-in browsers keep separate cookie stores. Attaching a browser profile does not establish website sign-in; reconnect the selected profile rather than substituting another browser. See [Browser](BROWSER.md).
- **Matched frontend/backend bindings.** Live preview frames, selected tabs, and input authorization share the active session binding. Reload the WebUI after upgrading the backend so stale frames do not attempt input.
- **Human boundaries.** Missing personal answers, validation errors, locked credentials, CAPTCHAs, 2FA prompts, and unsupported authentication flows require an explicit user handoff via **Take Over** or inline questions.
- **Receipt scope.** An input-delivery receipt proves Kageha delivered the input event, not that an external site accepted a form or completed a workflow. Verify the resulting page or confirmation receipt before retrying.

## Artifacts, delegation & retrieval

- **Deliverable verification.** Provider success or a generated archive does not guarantee visual layout, spelling, or dimensions. Review exported media and documents in **Files**, **Preview**, or **Canvas** before sharing.
- **Workspace isolation.** Delegated workers run in isolated workspaces; parent and child turns do not implicitly share arbitrary host paths without explicit handoff or copying.
- **Artifact provenance.** Chat artifacts are verified by their producing turn's SHA-256 checksum. Files modified or deleted externally after registration must be re-verified before reuse.

## Accounts, callbacks & security boundaries

- **Single-operator trust boundary.** Shared-token hosting is designed for a single operator; it does not provide multi-tenant user isolation for untrusted third parties.
- **OAuth & webhook callbacks.** Loopback OAuth requires the sign-in browser to reach the backend's callback listener. Public webhook and remote integrations require a reachable HTTPS callback with valid app credentials and scopes. See [Plugin connections](PLUGIN_CONNECTIONS.md) and [Linux deployment](LINUX_DEPLOYMENT.md).
- **Uncertain writes.** If an external send or mutation is interrupted after dispatch, Kageha records an uncertain receipt and stops rather than automatically replaying the write. Reconcile the external service before sending again.

## Platform & remote execution

- **SSH execution.** Remote SSH sessions require OpenSSH and standard POSIX utilities on the target host. See [kageha-execution](../crates/kageha-execution/README.md).
- **Git worktrees.** Isolated worktrees are working copies, not OS sandboxes, and require external writers to be quiescent during cleanup. See [kageha-workspace](../crates/kageha-workspace/README.md).
- **Desktop control & HUD overlays.** Native macOS Computer Use requires Accessibility, Screen Recording, and Input Monitoring permissions; Linux desktop control requires X11/Xvfb on the target host, and transparent click-through Linux HUD/AR overlays require an X11 compositor (such as `picom`, `xfwm4`, or GNOME/KDE compositing) with GTK3 + WebKit2GTK.
- **Canvas widget sandbox.** Canvas HTML/SVG blocks run inside sandboxed iframes (`connect-src 'none'`, no external network requests) and refresh live local data through host bindings (up to 120 refreshes per 60 seconds, i.e., 1 Hz per block).
