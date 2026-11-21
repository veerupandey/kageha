# Reusable project lessons

Kageha can draft small lessons from successful, verified turns using the existing
optional memory extractor. Lessons capture workflows, corrections, debugging
patterns, gotchas and conventions without requiring a full skill.

A lesson contains a title, an applicability trigger, an action, a reason, a
verification step and references to user text, captured trace lines, recoveries or
verified facts. Only references supplied to the extractor are accepted. The referenced
source text is retained in the memory record's verification evidence alongside
the source session and turn IDs. References establish provenance; human review
determines whether the advice follows from that evidence.

Lessons start as `candidate` records and are excluded from confirmed-memory
recall. They use the existing project, user, agent and channel boundaries, candidate
expiry, security screening and capture deduplication. No database migration or
additional provider is needed. Existing memory and learning switches still apply;
`KAGEHA_MEMORY_LLM_EXTRACT=off` disables lesson extraction too. Recovery-bearing
turns can use the extractor even when ordinary facts were already found. Calls
use the configured memory model role and existing extraction timeout, with an
output allowance of 1,600 tokens shared between facts and lessons.

## Review and reuse

1. Use `memory_inspect(state="candidate", scope="project")` to find drafts.
2. Read the complete lesson and evidence with `memory_fetch("memory:<id>")`.
3. On an explicit user review request, call
   `memory_review_lesson(memory_id="<id>", approve=true)` to approve it, or use
   `approve=false` to reject it. The existing memory-mutation approval gate applies.
4. Approved lessons become searchable with `memory_recall`. The digest includes
   a larger lesson excerpt so the applicability, action and check remain useful.
   Fetch the full record whenever the excerpt is truncated.

Review changes the state and writes an audit event in one SQLite transaction.
It preserves the original authorship and evidence and refuses stale reviews or
reviews outside the current scope. Expired candidates cannot be approved, even
before the periodic pruning worker runs. Rejected lessons become `retracted`.

## Portable memory

`memory_export_lessons(limit=20)` returns a `kageha.lessons.v1` JSON document
containing reviewed lessons from the current project/user/agent/channel scope,
including their source session, turn and evidence. It exports at most 50 lessons
per call. Export is read-only, performs another security check, and does not write
files, install skills or send data to another service.
Expired lessons are excluded. The database filters lesson kind before limiting
rows, so a large collection of newer project facts cannot hide older lessons.

Memory extraction uses a deadline on the asynchronous provider call and a bounded
wait in the capture worker. If a provider blocks its event loop, the caller still
returns at its deadline. Only one extraction can remain in flight per process;
other captures retain their ordinary deterministic extraction instead of creating
more threads. A lingering call runs in a daemon thread and cannot block process
shutdown. This bounds the queue's wait; it cannot forcibly terminate a provider's
uncooperative Python code or retract a remote request already sent.

Both tools are available through Kageha's existing tool registry and MCP server.
The safe-only MCP configuration includes read-only export and excludes review.
An MCP client can retrieve approved project knowledge without a second memory
database. External trace ingestion and a dedicated Learning UI are not included.

The design draws on Beacon's [lesson quality guidelines](https://github.com/Asymptote-Labs/agent-beacon/blob/473c18434d7336cccb34ef9ca3694339088bbbc8/agent-skills/skills/beacon-memory-distill/references/lesson-quality.md)
and [reviewed cross-harness memory workflow](https://github.com/Asymptote-Labs/agent-beacon/blob/473c18434d7336cccb34ef9ca3694339088bbbc8/docs/concepts/cross-harness-memory.mdx).
