---
name: harness-self-diagnosis
description: Diagnose harness, sidecar, routing, or channel friction in the assistant harness or Kageha and propose a minimal tested fix without bypassing safety boundaries.
---

# harness-self-diagnosis

When execution is blocked or degraded by harness behavior (missing sidecar binary, stale API route, routing misfire, OAuth reconnect, or UI/proxy mismatch):

- Separate hard safety boundaries (outbound gate, channel verification, auth/HMAC tokens, approval stops, receipt honesty) from accidental harness friction. Never weaken or bypass safety invariants.
- Locate the exact root cause in the active workspace, local source checkout (if present), runtime state, or daemon logs before concluding something is impossible.
- For workflow or prompt-level friction, fix it directly via Kageha skills when authorized; for missing host setup or expired OAuth, state the exact single action needed.
- For compiled harness or UI bugs, when source is locally available, prepare or propose a minimal, lean patch with unit tests and the exact build/restart command for owner approval; otherwise report the exact failing endpoint, error, and reproduction so it can be fixed upstream.
