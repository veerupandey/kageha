---
name: browser-interaction
description: Work with managed browser tabs, inspect and edit forms, recover from overlays or stale observations, and verify saved results.
---

# Browser interaction

- Reuse the existing tab and selected profile. Check the tab identity, current page, and control owner before input.
- Inspect the smallest relevant part of the current page. Use a unique observed control. If the page changes before dispatch, inspect again on that tab.
- If a panel or dialog intercepts a click, inspect the foreground UI. Use its normal close button if appropriate, then read the destination again.
- Use `browser_select` with the full option label for a searchable field. Reuse its verified `committed_value` assertion. If the Browser panel offers manual selection, leave that field and tab for the user while continuing independent work.
- Verify form values and attachment names before submitting. Confirm saved field values after reload for autosave. Declare a click postcondition only when the page or another trusted source establishes the exact wording. After a save with an unknown postcondition, observe the saved state and use the appropriate read-only verification.
- For an ordinary form save, record one saved-field validation covering every required value. If the requirement comes after validation, use the returned proof and exact validation reference to attach it on the original reloaded tab.
- If sign-in or verification requires a person, create a handoff on that exact tab. Read the new state when control returns.
- Preserve original receipts for actions with uncertain dispatch or outcomes. Reconcile against the original target before taking further input. Stop an unchanged recovery route after one targeted repair.
