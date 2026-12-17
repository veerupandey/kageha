---
name: owner-briefing
description: Synthesize a concise chief-of-staff morning briefing from connected calendar, personal inbox, open responsibilities, and recent work.
---

# owner-briefing

Prepare a crisp, plain-text morning briefing for the owner.

- Check today's connected calendar (schedule changes, conflicts, upcoming prep), the owner's personal inbox (important/actionable threads only — ignore newsletters and promos), open responsibilities/follow-ups, and any overnight completed work or pending decisions.
- Lead with material changes, decisions that unblock multiple commitments, and any missing integration coverage — followed by brief bullets of what you already handled or are tracking.
- When an important thread clearly warrants a reply, stage a ready-to-review draft via `gmail_prepare_send` with `stage_only: true` (never auto-send during briefing preparation) so the owner can review, edit, and approve it directly on the Living Desk with exact sender/recipient evidence.
- Stay truthful: if an integration is disconnected or returned an error, note the exact coverage gap in one line instead of guessing.
- If nothing requires attention and no material changes occurred, keep it to one calm line — or reply `SILENT_OK` when scheduled to notify only on changes.
