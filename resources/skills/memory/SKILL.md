---
name: memory
description: Durable memory mechanics and trust rules — reading, updating, correcting, and forgetting facts across turns without storing secrets.
---

# memory

The owner profile digest (when set) is already injected at turn start. Use the memory tools directly when you need to recall, store, correct, or forget durable facts:

- **Search:** `memory_search(query)` — search durable notes in the current workspace scope. For known personal preferences or contacts, also check `memory_get(id: "user-profile")` if search is inconclusive.
- **Read exact note:** `memory_get(id)` — fetch the full note and its current `revision`.
- **Save or update:** `memory_put(id, body, expected_revision?)` — pass `expected_revision` from `memory_get` when updating an existing note so concurrent edits are never silently overwritten.
- **Forget:** `memory_delete(id, expected_revision)` — always fetch first (`memory_get` or `memory_search`). If multiple notes could match what the user wants forgotten or corrected, list the candidate IDs and ask before mutating.

## Trust rules

- Current user text and verified turn evidence always outrank stored memory.
- Only mutate memory on explicit user requests ("remember that…", "actually I prefer…", "forget…") or clear durable preference corrections.
- Never store passwords, API keys, tokens, OTPs, raw tool/web dumps, or unverified guesses.
- Put reusable procedures in skills, not in memory notes.
