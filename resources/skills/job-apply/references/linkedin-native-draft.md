# LinkedIn Easy Apply in a signed-in Mac browser

Use the Mac browser window selected in the right panel. Inspect its exact PID and window ID with `computer_inspect` and `condense=false` to see the actual Accessibility hierarchy. A managed profile with the same browser name can have a separate sign-in state. If the user switches browsers, confirm the job and draft again on the newly selected target before acting.

Before any upload, and after an upload that may have reached LinkedIn, inspect the current draft. Confirm all three in the same fresh read with `computer_validate` when available.

1. The browser’s own address field identifies the exact posting on LinkedIn. Check the HTTPS LinkedIn hostname and exact requisition in `/jobs/view/<id>/` or an observed LinkedIn job search route with the matching `currentJobId`. Use the address field’s exact observed value with `region: "application"` and its observed toolbar ancestor. Disregard URLs shown inside the webpage.
2. The open dialog identifies the correct employer. Confirm its matching heading and the exact résumé filename in the selected control. Use `region: "web_content"` and scope both elements to the same uniquely named dialog. Match the selected radio's actual AX value and type, typically the number `1` or boolean `true`. A filename in a list or a transient upload toast does not establish the selection.
3. For a draft requested ready for review, verify the enabled **Submit application** button inside that same dialog and read back the required fields against sourced answers. If the résumé is already selected but the form is still on an earlier step, keep the selection and continue to review.

Use the returned `computer_state` proof with the draft outcome. If an older declaration needs correction, amend the same outcome and attach the exact `evidence_reference`. A passing readback of the requested state resolves an uncertain upload receipt. Keep the existing file selection and leave a draft-only request at Review.

If an upload is actually needed, verify the exact authorized file in the native chooser. Observe the chooser by its own window ID when it appears in `computer_windows`. Use its observed `AXOpen` action when available, otherwise verify the selected file before activating **Open**. Read back the browser after the chooser closes. When the read is incomplete or ambiguous, obtain a better observation before deciding whether an upload is needed.

For a request to submit, follow the parent skill’s receipt and confirmation procedure. These draft checks establish the state before submission.
