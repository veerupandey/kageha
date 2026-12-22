---
name: teach-from-demonstration
description: Distill a privacy-scrubbed browser Watch-Me-Once demonstration trace into a reusable, parameterized, versioned SKILL.md via skill_author.
---

# Teach From Demonstration

When the owner finishes a **Watch-Me-Once** browser demonstration, you receive a scrubbed JSON `teaching_trace` containing only safe semantic actions (`navigate`, `click` with `{ tag, role, name, sensitive }`, `type` with character counts or `redacted: true`, and control keys like `Enter`/`Tab`). Typed values, passwords, OTPs, URL query values, and vault secrets are intentionally stripped before you see the trace.

## Procedure

1. **Infer the reusable workflow & parameters**
   - Group raw steps into clear semantic stages (e.g., open portal, sign in if needed, filter/search, extract or submit, verify confirmation).
   - Replace dynamic or user-specific inputs (dates, search queries, recipients, report names, credentials) with explicit named parameters (`<query>`, `<month>`, etc.).
   - Never guess, reconstruct, or embed passwords, OTPs, tokens, or personal private facts. Where authentication or sensitive fields (`sensitive: true` / `redacted: true`) appeared, instruct the future run to reuse the signed-in browser session or hand off to the user for login/2FA.

2. **Preserve safety & autonomy boundaries**
   - State concrete verification checks (what confirms success on the page).
   - For irreversible external side effects (payments, deletions, public posts, emails to external recipients), instruct the future run to confirm before final submission unless explicitly authorized.
   - Do not hardcode fragile CSS selectors or pixel coordinates; use semantic labels, roles, URLs, and goal-oriented navigation so the skill stays resilient across UI updates.

3. **Save via `skill_author`**
   - Pick a short, descriptive kebab-case skill name (`[a-z0-9-]`, e.g. `download-aws-invoice`).
   - Call `skill_author(op: "save", name: "...", provenance: "demonstration", content: "---\nname: ...\ndescription: ...\n---\n...", fixtures: [...])` with at least one meaningful behavioral fixture verifying the key steps.
   - Report the saved skill name, revision, parameters, and a concise summary of the recorded workflow (and note that it can now be invoked anytime or attached to a Living App Event Reflex).
