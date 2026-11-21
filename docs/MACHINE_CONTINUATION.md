# Machine continuation and desktop reliability

Main task defaults are 128 steps in Normal, 256 in Plan, and 512 in Goal,
with a $10 spending cap. Browser/desktop episodes retain their separate
80-step allocations. `KAGEHA_MAX_STEPS` and `KAGEHA_MAX_USD` override the
defaults; existing explicit settings are not migrated. These are allowances,
not target consumption. Durable child-job deadlines and allocations are separate.

After the initial automatic step extensions, fresh deliverables or fresh
monitor-confirmed desktop/browser progress can earn further extensions of at
most 80 steps each. Dollar limits do not grow with step allowances. The existing
80%-of-spend approval still applies.

Machine browser routing stays inside the selected machine by default during
cold starts. `KAGEHA_MACHINE_BROWSER_STRICT=0` explicitly allows host fallback.
Desktop observations are consumed before dispatch, and observations/actions
are serialized within the tool registry. Batches accept at most 24 actions.

The desktop bridge serializes concurrent clients and caches failures as well
as successes so reconnecting clients cannot replay a partially completed batch.
Offline stdio transport does not replay mutations after a lost response: it
reports an unknown outcome and requires another observation. This is not a
durability guarantee across bridge/container restarts.

Restart Kageha and rebuild/recreate the machine image to load both host-side
and in-container changes. Existing running containers retain their old bridge.

## Server and machine permissions

Server and active-machine sessions automatically approve routine shell network
requests, generated helper tools, and ordinary desktop input. Container sudo
is distinguished from host sudo. These grants are local to the turn's approval
gate and follow the current execution environment; they do not set process-wide
Full access or change local/macOS approval behavior.

Set `KAGEHA_SERVER_AUTONOMY=0` or `KAGEHA_MACHINE_AUTONOMY=0` to disable the
respective automatic grants. Explicit approval requests, host escapes,
classified destructive commands, messaging/MCP gates, browser takeover, and
spending approvals are not bypassed by this profile. This is an approval
policy, not an additional OS sandbox or a classifier for every possible shell
script's external effects. Server execution retains the configured OS boundary;
machine execution retains its container and mount boundaries.

## Bounded execution recovery

Server and machine turns can recover from repeated identical failures or a
per-tool failure streak twice per turn. The controller keeps the task active,
records `execution_recovery`, and asks the model to inspect state and change
strategy. Browser guidance covers fresh selectors and upload staging; desktop
guidance requests a current target and observation. Recovery does not execute
these repairs automatically or guarantee they will succeed.

Previously failed calls stay blocked, even after recovery. Exact failure
history, chronic failure history, journal holds, and global loop detectors
remain intact. Cancellation, the current step/spend ceiling, pending user
questions, and post-checkpoint aborts prevent this recovery path. Local/macOS
behavior is unchanged. This does not yet recover generic no-progress stops,
make processes durable, or add provider-specific reconciliation adapters.
