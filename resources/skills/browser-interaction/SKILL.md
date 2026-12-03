---
name: browser-interaction
description: Work with managed browser tabs or a user-selected signed-in Mac browser. Use for interactive sites, dynamic forms, sign-in handoffs, stale controls, and saved-state verification.
---

# Browser interaction

## Choose the browser and observe

- Reuse the selected tab or Mac browser window. Confirm the page, sign-in state, and control owner before input. Use an authorized connected integration for account reads when it covers the operation and the owner has left the surface open.
- For a public page that only needs reading, use `web_fetch`. Use a private managed tab when interactive public browsing is needed and the user has not selected a target. A managed profile name does not identify an existing Mac window.
- Keep an active draft on one tab. Use a separate tab for independent work, then reselect the draft and inspect its state. Close disposable tabs when finished. At capacity, reuse or close a suitable tab before opening another one. Verify an uncertain close by listing tabs.

## Fill and verify forms

- Inspect the smallest relevant region. Use unique observed controls. After a modal, menu, or navigation changes the page, refresh references before dependent input. If an overlay intercepts a click, inspect its foreground controls and dismiss it through its normal close button when appropriate.
- Use `browser_select` with the full visible option label for a searchable field. Keep its committed-value assertion. When a selection remounts dependent fields, perform that selection alone and use the returned form observation or take a fresh snapshot. For an address, verify the country before filling dependent province or postal fields.
- Verify required values, selected attachments, and authorized consents on the exact review tab. Click Save once with `observe_after=true`. If the page indicates saving is still in progress, wait for its result before reloading. Use the fresh observation and the committed field assertions with `browser_reload`. The `readback` checks the new document and returns the evidence. If you already reloaded, use `browser_validate` with `after_reload="current"`. When the declared outcome has no typed proof yet, pass the returned saved-fields proof and validation reference together in `amend_required_outcome`.
- Preserve the request ID of any uncertain action. Read its original receipt and reconcile current state before considering further input. If one targeted recovery leaves the state unchanged, keep the draft and continue independent work.

## Sign-in and takeover

- When a page reports `browser_access.kind=sign_in` and the task requires account access, preserve the current tab. Use an applicable connected integration or call `browser_open` with the original URL and `profile=personal` when there is a connected profile. Pass `profile=comet` or `profile=chrome` if the owner named it. Verify the site and signed-in state on the new tab before acting.
- A managed Chrome or Comet profile may be signed out while the owner's open Mac window is signed in. When the owner authorized that window, follow the exact selection in **Mac browser windows**, or find it with `computer_apps` and `computer_windows`. Read the browser address and account state with `computer_inspect`. Request `computer_request_control` if input is needed, then call `computer_observe` for that same window. When a choice of account or window is ambiguous, ask the owner to select it in the panel. Keep a user-selected Private tab for its sign-in handoff.
- A sign-in page or a missing email establishes lack of access or evidence. Check the existing account before proposing another one. Use the advertised vault tools for authorized password creation or rotation. Keep the staged candidate after an uncertain result and reconcile the original attempt. Commit the candidate after the site confirms that exact reset. Check sign-in in the original tab.
- If the advertised secure email-code tools apply, start the attempt before requesting the email. Fill the exact observed field using the attempt, sender, recipient, and configured mailbox. Use `browser_sign_in_handoff` or the panel for a human verification step. Keep the same tab and inspect it when the user returns control.
- Keep passwords, verification codes, and reset links out of chat, ordinary tool arguments, and saved artifacts. An active access hold stays on the original browser surface. Continue independent work while that hold is pending.
