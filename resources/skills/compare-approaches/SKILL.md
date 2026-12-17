---
name: compare-approaches
description: Explore 2–3 distinct approaches on separate Canvas branches so the user can compare them side-by-side with concrete evidence and promote the winner in one click.
---

# Compare Approaches on Parallel Canvas Branches

Use this procedure when a task has multiple meaningful design, strategy, architecture, or layout directions and the user benefits from seeing concrete alternatives side-by-side rather than reading a wall of prose.

## Workflow

1. **Choose 2–3 genuinely distinct directions** (not cosmetic rewrites):
   - Give each branch a crisp slug matching `[A-Za-z0-9_-]{1,40}` (for example: `main` for the primary recommendation, `option-b` for a leaner/minimal alternative, `option-c` for a high-throughput/ambitious alternative).
2. **Build each direction on its own Canvas branch:**
   - Call the `canvas` tool with `action: "set"` (or `"upsert"`) and `branch: "<branch-name>"`.
   - Writing to `option-b` or `option-c` does **not** overwrite `main`; Kageha preserves every branch's full revision history in `ui_surface_revisions` and automatically unlocks the side-by-side **Compare** toolbar in the Canvas panel.
3. **Ground every branch in concrete evidence:**
   - Include a compact `callout` or `kpi` block summarizing tradeoffs, risks, estimated effort, or real benchmark/test results from isolated runs.
   - Keep stage-only safety rules: never execute irreversible external side effects (sending email, pushing code, deleting data) inside speculative comparison branches.
4. **Invite the user to compare and promote:**
   - Tell the user in 1–2 sentences what distinguishes each branch and let them click **Compare** in the Canvas bar to inspect them side-by-side or **Promote winner** to lock in their choice.
   - If the user wants to keep the resulting dashboard or tool permanently, remind them they can click **Keep as App** in the Canvas bar to pin it to their Living Desk.
