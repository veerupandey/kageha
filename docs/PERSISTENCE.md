# Persistent execution in Kageha

Choose **Auto**, **Standard**, or **Persistent** in the composer. **Auto** inspects the request text and task configuration to select a budget: Goal work, scheduled runs, explicit long-running requests, and multi-step verified tasks qualify for the larger budget. The decision and reason are stored with the request. Use the manual override for ambiguous tasks; the selection applies to subsequent sends in the current UI until changed or reloaded.

| Mode | Active time | Model calls |
| --- | ---: | ---: |
| Standard | Up to 30 minutes | Up to 128 |
| Persistent | Configured maximum (default 24 hours) | Configured maximum (default 5,000) |

These are ceilings with request accounting enabled; lower configured limits still apply. Delegated workers, retries, and provider fallbacks share the request allowance. Changing execution mode grants no new tool permissions.

## Service controls

The packaged macOS launcher registers a login agent for the current user, so quitting the desktop app leaves the background service running. **Stop Service** unloads the agent and removes its login registration. **Pause All** persists until manual resume, including across service restarts, and prevents new dispatch at guarded boundaries while allowing an already-submitted operation to finish.

Authenticated owner endpoints:
- `GET /api/persistence/status` — reports the pause flag, active request count, prepared retries (`recovering`), earliest retry time (`next_retry_at`), wake state, and whether macOS idle-sleep prevention (`caffeinate`) is held for active persistent work on AC power.
- `POST /api/persistence/pause` and `POST /api/persistence/resume` — toggle global pause.
- `POST /api/settings/persistence` — update ceilings and optional per-route call limits:

```json
{
  "enabled": true,
  "max_duration_seconds": 3600,
  "max_model_calls": 160,
  "route_limits": {"codex": 160, "loopback": 0, "remote": 0}
}
```

Send `execution_mode` (`auto`, `standard`, or `persistent`) and optional `stop_at_ms` (Unix timestamp in milliseconds) on `/api/chat/send`. Pausing suspends active time while the absolute stop timestamp continues to advance. After two identical recoverable or blocked tool outcomes the agent receives a recovery hint; four unchanged failures stop further model attempts on that turn.

## Overnight checkpoint recovery

The background service owns the retry queue. On wake or service startup it checks absolute retry times and runs one overdue successor per interrupted request (deferring recovery during brief macOS maintenance wakes so sleeping time does not prematurely expire active retry budgets).

A budgeted persistent chat resumes from a ready checkpoint after a service interruption or transient provider outage. Retry backoff starts at 1.5 seconds for interruptions and 4 seconds for provider failures, doubles up to 15 minutes, respects longer provider `Retry-After` hints, and admits up to 64 automatic continuations per chain (over 12 hours of backoff within budget and hard-stop limits). Standard requests retain two short recovery attempts.

Before dispatch, Kageha rechecks the request budget, session, current turn, and execution target. Global pause survives restarts, and uncertain external writes, delivery receipts, authentication failures, and human approval/input waits are never automatically replayed.

Use `/api/chat/stream` with `event_stream: "session"` to detach at admission; a matching replay via `/api/chat/send` follows the original request through automatic recovery and returns the final result.

## Spending authority

The itemized checkout interface in [checkout.rs](../crates/kageha-loop/src/checkout.rs) requires a trusted connector, a current final quote, and an owner standing grant matching account, merchant, SKU, quantity, destination, currency, per-action limit, cumulative limit, and expiry. Connectors must use a stable order intent across retries and reconcile uncertain receipts. Browser checkout always requires explicit confirmation.

## Local verification

After building `kageha-loop` (`cargo build -p kageha-loop --bin kageha-loop`), run the offline end-to-end persistence suites with Node 24:

```sh
node crates/kageha-loop/tests/persistence_e2e.mjs
node crates/kageha-loop/tests/overnight_e2e.mjs
node crates/kageha-loop/tests/provider_outage_e2e.mjs
```
