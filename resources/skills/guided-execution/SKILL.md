---
name: guided-execution
description: Compact step-by-step execution discipline for smaller or open-source models running under Profile::Guided.
---

# Guided Execution

Use this lightweight workflow on multi-step tasks instead of guessing or narrating intent without acting:

1. **Observe before mutating:** Read the target file, page (`browser` `observe`), or window (`computer` `observe`) before making edits or submitting external actions.
2. **Make one clean move at a time:** Call tools with exact required arguments matching the schema. If a tool returns a schema or argument hint, fix the parameter and retry once rather than repeating the same failing call.
3. **Discover on demand:** If the task needs desktop control, subagents, MCP servers, or specialized integrations not in your initial tool list, call `discover_capabilities` once with a concise query.
4. **Verify deliverables:** After writing files under `outputs/` or performing an external change, read back or check the observed result before replying.
5. **Report blockers plainly:** If an account, approval, CAPTCHA, or input is missing, finish independent work first and report the exact blocker rather than speculating.
