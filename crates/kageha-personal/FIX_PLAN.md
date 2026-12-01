# Kageha Personal — prioritized fix plan

Based on the last 10 Codex sessions in `~/Projects/kageha_rust` (Nov 17–21, 2026) and a read of the current code on the Mac.

**Principle:** stop fixing single cases (Orto, Workday, one LinkedIn field). Fix the general mechanisms underneath, and count something as done only when a real phone shows it working.

---

## What the code shows

| Symptom you saw | Root cause in the code |
|---|---|
| "52", "7 or 7:30", "yes" start new tasks or lose the booking | `chooseTask()` in `integrations/personal/continuity.mjs:292` picks the task by matching words of 4+ letters between your text and task titles. Short replies have no such words, so it falls back to "latest live task" or asks "which one?". |
| Approval prompts again and again, cryptic codes | Yes/no is a regex (`assistant.mjs:314`, `hosted.mjs:254,271`) rewritten into `approve #<id> <code>`. Approval is per action, not per errand. |
| Fixes only work for one restaurant | `booking-search.mjs`, `booking-checkout.mjs`, `reservation-*.mjs` and the consent regex in `hosted.mjs:695,708` are TouchBistro-specific. |
| A fix "came back" broken | Deploys come from a dirty tree. 266 files are uncommitted on `veerubhai/personal-assistant-release`, and `crates/kageha-personal` is untracked, so a clean clone can't build Personal. |
| Monitor spam | Deadlines were only in the prompt (fixed Nov 21 in `monitors.mjs`, not verified on the iPhone). |

---

## P0: Stop the bleeding (1–2 days)

1. **Rotate the Poe API key** that was printed in the Nov 17 session.
2. **Save the work.** Commit the 266 changed files and the untracked `crates/kageha-personal`, `integrations/personal` and new browser/loop files in logical commits, then push to the private `kageha_rust`. Prove that a fresh clone builds and the tests pass.
3. **Move the git backup bundles** out of `/private/tmp` (macOS can wipe it) into `~/Backups/kageha/`.
4. **Use one deploy script.** It builds from a commit SHA, refuses to run on a dirty tree, refuses to deploy an older SHA than the one running, and exposes the SHA on `/health`. This prevents "UI deploy replaced backend with an older build".
5. **Put one outbound gate in front of every proactive text.** Control words (`stop`, `cancel`, `pause`, `status`) are handled before any task routing. Allow at most 3 unsolicited texts per thread per hour, enforce quiet hours, and never send background errors or approval requests to the phone.

## P1: Make it act like an assistant (about 1 week, the biggest win)

6. **Replace keyword task matching with explicit thread state.** Each thread stores a `focus_task` and a `pending_question` (expected answer: yes/no, time, number, choice, free text). Route an incoming text in this order:
   1. Control word, then act on it.
   2. It answers the pending question (for example "yes", "52", "7:30 please"), then bind it to that task. No new task, no "which one?".
   3. Otherwise a small LLM classifier gets the open tasks and returns `continue <id> | new | ambiguous` with a confidence score. Ask the user only when the result is ambiguous **and** more than one task is live.

   Delete the word-overlap heuristic in `chooseTask`.
7. **Approve the errand once, not each click.** Your approval covers scope: site, party size, date/time window, budget, and contact details to use. Inside that scope the agent fills forms, ticks required consent boxes and submits without asking. It asks again **only when terms change**. Remove "Approved." receipts and `#id` codes from texts. Replace the TouchBistro-specific consent regex with a general rule for required consent checkboxes.
8. **Keep hard limits as structured fields.** Extract budget, time window, party size and location into the task record. Check every proposal against them before sending, so "after 4:30" keeps the CAD 80 cap.
9. **Report outcomes honestly.** Every errand moves `proposed → submitted → confirmed by source`. "Booked" or "done" can only be sent with confirming evidence. Failures name the service at fault in plain words ("your Kageha sign-in expired", not "the restaurant").
10. **Set a retry budget in the harness.** The same tool with the same arguments and the same error stops after 2 tries and becomes a blocker. Clicks with no page change don't count as progress. Make this a harness rule with a test, not prompt advice.
11. **Generalize booking.** Turn the Orto/TouchBistro modules into a generic "reservation widget" skill (guest picker, date, time slot, contact form, consent, confirmation page). Keep TouchBistro as one test fixture and add one more booking site as a second fixture.

## P2: Background work (1–2 days; mostly built, needs proof)

12. A monitor can't be created without a deadline. It stops automatically when its parent errand completes or the deadline passes, and it texts only when something actually changes.
13. Background runs are read-only and can never ask for approval. Their errors go to the Personal desk, not iMessage.
14. Prove it on the iPhone: create a monitor, text "please cancel monitoring", let a deadline pass, and break Calendar access. Expect exactly one reply and zero spam.

## P3: Reply quality (2–3 days)

15. **Use one phone renderer for every channel and model.** It turns Markdown into plain text, sends diagrams (Mermaid) and tables as a PNG, and splits long text with emoji-safe splitting. When a reply hits the token limit it summarizes and offers "want the rest?", never an internal error.
16. **Fast first touch:** acknowledge within 3 seconds and give the answer or a progress update within 15 seconds.
17. **Use one persona prompt for all models,** with a tone regression test (warm, short, emojis where natural) run against every model in the fallback chain.
18. **Keep one model config with credentials in one place.** The Personal and shared vaults resolve the same way. Startup fails loudly if a configured model has no key. Run a live failover test by forcing the primary to return 500.

## P4: Messaging routes (ongoing)

19. **Linq inbound video:** follow up the support ticket. Meanwhile, if you say you sent a video and none arrives within 2 minutes, Kageha replies with the workspace upload link. Run Sendblue's free sandbox in parallel for inbound video.
20. **Automate onboarding.** The invite flow registers the tester's number on the Linq line through the API and verifies it before the invite is sent. This prevents the lost first message.
21. **Use a stable callback URL for OAuth** (the ngrok fixed domain now, your own domain on the VM). Track Gmail token refreshes and warn on the desk before a token expires.
22. **WhatsApp:** confirm delivery on the handset. Keep it for personal and self use because of Meta's terms on general AI assistants.

## P5: A test suite on a real phone (start alongside P1)

23. **Build a nightly live acceptance suite** that sends from Messages and WhatsApp on the Mac to the live pilot. It checks Linq/WhatsApp receipts and the agent database, not just fixtures. The scenarios come from real failures:
    - "Book Orto for 4" → "7 or 7:30 both fine" → "52" → "yes" → confirmed, one task, ≤1 question
    - change the budget or time mid-errand → constraints kept
    - "please cancel monitoring" → stops, one reply
    - revised Gmail invite → zero texts at the old time, one at the new time
    - video in → description; image request → actual picture in thread
    - long lesson → no error; diagram → PNG
24. **Score each run** on: completed without help, questions asked, duplicate sends, time to first reply, and spam count. "Ready" means 9/10 scenarios on 3 nights in a row with zero duplicates or spam.
25. **Working rule for Codex sessions:** don't report a fix as done unless the relevant live scenario passed. "Simulated only" must be stated up front.

## P6: Hosting, repo, and safety (after P1–P5 pass)

26. **CI:** fix the GitHub Actions billing limit, or run a self-hosted runner on the Mac. Finish the Ubuntu x64 qualification.
27. **Move to a VM** (Hetzner CX33, or GCP using your credits) with its own Gmail OAuth, Linq webhook and hosted model. Repeat the Mac-offline revised-invite test, **confirmed on the iPhone**.
28. **Repos:** keep Personal inside `kageha_rust` for now. Later, define the library boundary (runtime, tools, browser) and make Personal depend on a pinned version. Add a script that syncs releases to the public `kageha` repo.
29. **Codex guardrails:** sessions currently run with approvals off and full access. Require confirmation for outward actions: public posts, deleting repos, messages to third parties, and spending money. This would have prevented the public LinkedIn post.

---

## Order and rough effort

| Week | Work |
|---|---|
| Now (1–2 days) | P0 (1–5) |
| Week 1 | P1 (6–10) plus the P5 suite skeleton (23) |
| Week 2 | P1 (11), P2, P3, P5 scoring (24) |
| Week 3 | P4, then P6 once the suite passes 3 nights in a row |

**First concrete task to give Codex:** item 6 (thread state replacing `chooseTask`), with scenario 1 of item 23 as its acceptance test.
