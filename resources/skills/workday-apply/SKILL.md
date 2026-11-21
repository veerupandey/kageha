---
name: workday-apply
description: Complete an authorized Workday application through the managed Kageha browser. Handle sign-in, React forms, uploads, review, and submission evidence using the current session tools.
metadata:
  version: "1.5.0"
  author: kageha
---

# Workday applications in the managed browser

Use this procedure only for an application the user authorized. The job-apply skill owns screening, tailoring, and the answer pack; this skill covers form mechanics.

## Browser and control

Inspect `browser(action="status")`, open tabs (`browser(action="tab", tab_op="list")`), durable pending user questions, existing application notes, and `browser(action="observe")` first. Resume an existing draft tab before opening anything new. Use `browser(action="tab", tab_op="open", url=...)` only when the exact application is not already open. Keep every action on that tab so the right Browser panel follows the work.

Use the unified `browser` tool (`observe`, `run` with `input`/`js`/`cdp`, `handoff`) or `kageha browser` from `shell`. The `browser-interaction` skill covers observations, DOM evaluation, and direct input. For Workday's custom widgets, identify the observed control and verify the committed value after the interaction.

If the user controls the tab, wait until they return control. Use `browser(action="handoff", reason=...)` when the page requires a manual sign-in, CAPTCHA, or 2FA step.

## Procedure

1. Confirm the exact employer, requisition, and application URL from the authoritative posting. Do not guess tenant paths or identify a job by title alone.
2. Inspect whether the page requires Sign In or Create Account. Prefer recovering an existing authorized account. Check authorized Gmail via `integration_read` for activation, reset, or sign-in messages before asking the user. Validate the exact employer tenant and email destination; do not follow unrelated reset messages. When `browser_secret` is available, use `browser_secret(operation="credential_get")` and `browser_secret(operation="fill_credential")` for vault passwords, and `email_code_start` / `fill_email_code` for mailbox OTPs; never generate a password in model text, put it in ordinary fill, or save it in artifacts. Use the same credential reference for confirmation and later sign-in. Verify the resulting page after the account button; filling a password is not sign-in evidence. Create an account only when authorized and recovery confirms no existing account. Check the page before waiting for a code; some sites do not send one. Keep codes and reset tokens out of narration and saved artifacts and avoid repeated resends. Request `browser(action="handoff", reason=...)` only for a missing credential capability, inaccessible second factor, CAPTCHA, or missing authorization.
3. Inspect each form step with `browser(action="observe")`, create a compact question-to-control map, fill independent stable controls via `browser(action="run", input=...)`, and read back their committed values. When a click changes a menu or page, call `browser(action="observe")` again before reusing references. Do not inject raw DOM value setters that bypass React state. For comboboxes, click the visible option and verify selection. If several buttons say only “Select One,” inspect their exact IDs and associated labels or ancestor fieldset context. Match each ID to a fresh observed reference; never choose by index or guess which question an open menu belongs to. Read back that same question's selected value before saving. Use the date picker if typed dates do not commit.
4. Upload the actual tailored resume with `browser(action="run", input={"upload": {"target": "<css-file-input-selector>", "path": "<inputs/... or outputs/...>"}})`. For work history or education, count existing entries before adding; retries can duplicate records. Do not add a duplicate to recover from an uncertain click.
5. After Save and Continue, verify that the next step appeared and inspect validation messages. Repair observed errors rather than repeating the same batch blindly.
6. At Review, read back the complete application against the answer pack. Submit only within the user's existing authorization, asking only if a material new commitment or required fact is outside the existing authorization.
7. Verify an actual confirmation or candidate-home entry for the exact requisition. Use native linked receipt confirmation for formal evidence; a screenshot alone is not submission proof. Update the tracker with the actual observed status. A login screen, click, or uncertain redirect is not submission evidence.

A genuine authentication or missing-answer blocker is a valid handoff. State exactly what is needed and preserve the task for continuation.

## Segmented dates and styled checkboxes

A date's accessible Month/Year input may be tiny while a separate visible segment
displays its value. Direct Year focus can redirect to Month. Complete the date
before clicking elsewhere: fill Month, observe its actual focus, press ArrowRight
to the next segment, observe Year focus, then type the year with normal key
presses. Verify the complete visible date and cleared validation. Try Tab once
if ArrowRight does not move focus. Do not force-click tiny hidden input geometry,
inject values, or leave a partial date while editing other controls: validation
on blur can reflow the page and interrupt the next click.

Use `browser(action="run", input={"click": ...})` on a checkbox's visible associated label (or inspect its checked state via `browser(action="run", js=...)` / `observe`) and verify the committed checked state. If the page changes during the click, observe first before retrying so you never accidentally toggle a checked box back off.

## Upload recovery

Inspect existing attachment filenames before uploading. Use a unique observed CSS file-input selector for `browser(action="run", input={"upload": {"target": "...", "path": "..."}})`, not an accessibility `e`-reference. Some widgets clear `FileList` immediately after accepting bytes — observe the visible attachment list on the page before uploading again so you do not attach duplicate resumes.

After repairing a widget, continue the remaining authorized draft work. Known
resume facts and an intermediate successful field are not missing-answer
blockers. Before the final report, take fresh state and report the actual current
step, rather than repeating an obsolete account or validation failure.

## Final submission and completion routes

Use the advertised deferred-confirmation submission path when success wording is not known in advance. Preserve the original final-click request ID and never dispatch a second Submit after a returned or uncertain action. An empty pending list is not empty receipt history: recover the original request by outcome or request ID. Reconcile once using the actual site result; do not guess evidence references.

Workday's `jobTasks/completed/application` route omits the requisition. Native confirmation may bridge it only from the original protected job receipt with exact tenant, same tab/document/profile/session continuity, and a visible Application Submitted dialog with affirmative confirmation. Similar URL, job-description text, a candidate-home page, or another document cannot substitute for that provenance. Preserve the exact requisition including numeric suffixes. If the adapter cannot establish provenance, report site confirmation and its formal evidence limitation once; do not resubmit or navigate to reconstruct proof.

## Bounded recovery and sourced answers

Refresh affected controls once after a stale reference or React remount. Use the existing mapping for unchanged fields instead of repeatedly reading full snapshots or spilled files. Honor recovery and unchanged-read exhaustion; a new observation ID is not a new form state. After a genuine user answer or verified field change, continue from the current draft.

Scope custom dropdown options to the associated question/menu, including truthful offered Other/Not Listed source options. Verify a styled checkbox by its checked state rather than hidden-input visibility. Keep date segments together until the full date commits. A pending submit safeguard never authorizes input through a different transport.

Keep exact HR questions and explicit answers in private session context. Separate conditional follow-ups, citizenship, existing authorization, future status needs, and relocation. Do not infer answers from earlier related questions or resume omissions. Verify sign-in on the exact tenant; a vault credential reference or another employer's login is not proof. An explicitly authorized password reset is bounded to that account and attempt.
