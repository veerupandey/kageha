# Durable input history

Standalone and fixture backends store receipts and control grants in the private
`action-journal.sqlite` database. SQLite runs in WAL mode with `synchronous=FULL`.
There is no lifetime receipt or grant count ceiling. A committed receipt is required
before input dispatch; a failed completion write leaves the original pending receipt
in place. Never delete pending receipts to restore input.

On first startup the daemon imports `action-receipts.json` and `action-grants.json`
in one transaction. It verifies source SHA-256 digests, receipt counts and stored
payloads, and records the import manifest in `meta.legacy_import`. Original files
remain unchanged. Unknown payload properties survive import and receipt transitions.
A failed import rolls back and leaves recorded input unavailable. Reads and receipt
lookup do not require a successful writer probe.

The private `action-backend` marker becomes `standalone-sqlite-v1` (or
`fixture-sqlite-v1`). Logical protocol backend names stay unchanged. Older JSON
writers reject this marker. After migration, rollback must use a SQLite-capable
binary; do not restore an old JSON writer or overwrite current receipts with a
pre-migration backup. A conservative fallback can be built with
`cargo build --release -p kageha-browser --no-default-features`: it retains SQLite
history and numeric receipt readback but refuses new number fills.

Health and browser selection expose `input_status` separately from connection
liveness: `ready`, `reason`, `storage`, `receipt_count`, `pending_count`, and a
recovery `revision`. Storage failures pause all recorded input, regardless of tab
or input method. The daemon probes recovery after a short cooldown and advances
the revision only after a durable write succeeds. Page reads, preview and historical
receipt lookup remain available where the browser/database is readable. A database
that is actually corrupt cannot provide reliable receipt lookup.

Number fills use native Chromium input events. Empty clears; malformed or nonfinite
HTML numbers fail before dispatch. Decimal equivalence uses exact digit/exponent
normalization (`3.00`, `3`, `30e-1`) rather than floating-point equality. Values are
never clamped or rounded to min/max/step. Results report native constraint validity
separately from confirmed value readback. Salted evidence/probes add
`comparison: numeric_decimal_v1`; old evidence defaults to exact text comparison.
Receipts contain commitments, not plaintext input values.

The host supplies trusted recovery context outside model arguments. Journal failures
block input globally immediately. Field eligibility failures get two attempts at
one semantic target and eligibility revision; snapshot IDs do not reset them.
Stale-observation failures reset on a valid fresh observation. Counters survive
checkpoints. Independent verified work can continue, but after two steps without
objective progress following suppression the runtime enters a bounded wrap-up.
Uncertain actions remain fenced for observation and reconciliation, never replay.

Regression commands:

```sh
cargo test -p kageha-browser -p kageha-runtime
KAGEHA_BROWSER_BIN="$PWD/target/release/kageha-browser" node crates/kageha-browser/tests/numeric_journal.mjs
KAGEHA_BROWSER_BIN="$PWD/target/release/kageha-browser" node crates/kageha-browser/tests/tab_lifecycle.mjs
```

The numeric fixture uses an isolated external Chromium profile, imports 1,024
legacy receipts, performs 1,200 real numeric fills, restarts the daemon, and checks
old receipts and unchanged legacy files. It never opens a production account.

## Independent application confirmation

`submission_context` reads the actual LinkedIn job, employer, available account
identity and browser session. The host pins that context before submission.
`browser_reconcile` keeps `mode: original` as its default; `mode: confirmation`
requires the original `request_id` and linked `outcome_id`. It reads an owned
original or same-application tab without selecting it or taking input control.
Only an affirmative sent modal or Application submitted status qualifies.

Native `confirm_submission` atomically appends a read-only `verify` receipt and
a `resolution.request_id` on the original click. The original state, expected
condition and identities remain intact. Pending input fences ignore a resolution
only when its corresponding verified receipt exists in the same workspace and
links back to that original action. Metadata failure leaves the original fenced.
Legacy recovery requires a saved observation before the submission audit marker,
matching the original document, target, job URL and employer. Account-less legacy
recovery requires continuity of the original document; cross-tab recovery needs
matching account and session identity.

`browser_receipts` defaults to an explicitly labeled selected-tab pending list.
Use `outcome_id` for logical-task history across continued turns, or `request_id`
for exact lookup. Empty pending results do not imply history deletion. The
authenticated POST `/api/sessions/CHAT/browser/confirmation` accepts an original
`request_id` for operator recovery; it records and attaches the same host-verified
evidence without running a model or resuming any application flow.

The `submission-confirmation` feature controls admission of new confirmations.
Conservative builds retain the ability to read existing confirmations and
resolutions. Evidence retries share a stable submission identity across tools;
only changes in real proof state or accepted required-outcome evidence reset the
bounded window. Diagnostic file creation and repeated reads do not reset it.

### Submission without pre-known wording

For HTTPS application pages, `browser_click` can use
`application_submission: true`, a recorded `outcome_id`, and
`confirmation_mode: observe_after_submit`, without expected selector, text or URL.
The host captures the provider, job, profile/session, tab and document before
dispatch and binds a `browser_submission` obligation to that identity. It commits
the reservation before input and rejects an existing attempt for the same job,
including an attempt from another continued turn or tab.

Native `await_confirmation: true` leaves the click receipt `returned`, even when
input delivery is acknowledged. It never treats delivery as application success.
All subsequent input/navigation on that tab stays fenced across daemon restarts.
Only an independently observed affirmative site result can add a separate verify
receipt and resolve the hold. Workday matching requires its exact requisition and
original document/session continuity; job-description text, review screens,
validation errors, lookalike domains and unbound documents cannot establish proof.
The exact tenant route `jobTasks/completed/application` may retain the original
job identity only through that protected receipt, same origin/tenant, tab,
document, profile/session and a visible affirmative confirmation dialog. Numeric
requisition suffixes are preserved. Previously captured URL commitments remain
unchanged. `submission_context` accepts an original `request_id` for a read-only
probe of this bridge before reconciliation. If the original document was replaced,
`confirmation_document_changed` terminates that proof route immediately; keep the
observed site result and report the formal limitation without resubmitting.
Unknown providers are bound to a host-captured URL commitment and remain pending;
they cannot produce automatic success proof. Read the actual result and report the
verification limitation once. Never submit again merely to obtain proof. Existing exact-postcondition submissions retain their original semantics.

Regression: `KAGEHA_BROWSER_BIN="$PWD/target/release/kageha-browser" node crates/kageha-browser/tests/deferred_submission.mjs`.
