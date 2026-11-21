# Durable delegation and graph observation

`spawn_subagent`, `spawn_subagents`, and `spawn_task_graph` submit work through the
same durable JobService. Acceptance means the job was recorded, not completed.
Use `wait_agents` to observe results and `cancel_agent` to request cancellation.

Supply only one representation per call. Typed assignments and the task/JSON
argument forms remain supported:

- `spawn_subagent(assignment={"task": "...", "brief": "..."})`
- `spawn_subagents(tasks=[{"id": "research", "task": "..."}])`
- `spawn_task_graph(nodes=[{"id": "research", "task": "..."}], graph_id="report")`

Assignments share one validation contract for task, ID, brief, inputs, dependencies,
resource keys, and validation requirements. Unknown fields and mixed representations
are rejected before submission. Nonempty per-assignment `provider_preferences` and
`skill_versions` are unsupported and fail explicitly. Workers inherit the parent's
restrictions and effective model, or their configured saved persona model. Input
files are staged into worker snapshots; supplied hashes are checked before dispatch.

`spawn_task_graph(resume=true, graph_id="report")` observes the existing graph's
scoped durable jobs. It does not dispatch another copy, reset uncertain work, or
replay failed operations. Supplied nodes and settings must match the saved graph.
Choose a new graph ID for separate work after reconciling prior side effects.

Durable jobs are enabled by default. With `KAGEHA_DURABLE_JOBS=0`, new delegation
and background RPC submission fail explicitly; no alternate executor starts.
Saved job records remain readable for history and migration.

Worker transcript observers stream recorded activity without owning execution.
Closing a trace does not cancel a worker. Explicit worktree requests require a Git
repository. Cleanup preserves committed changes, uncommitted changes, and ignored
files; only an unchanged, owned checkout is eligible for automatic removal.
