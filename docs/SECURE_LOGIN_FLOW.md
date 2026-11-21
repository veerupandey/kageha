# Browser sign-in handoff

Ask the agent to perform a task on a website. When sign-in is needed, the agent
opens the site and calls `request_secure_login(purpose=...)`.

1. Chat shows **Sign in to continue**, with the website and requested task.
2. **Open sign-in browser** gives you control of the existing browser panel.
   Enter your password and complete MFA directly on the website.
3. Confirm that sign-in is finished, then choose **Approve access and resume**.
   The waiting tool returns and the agent continues automatically.
4. The agent performs the requested task and calls `browser_end_access`.
5. **Revoke access** in the browser panel stops further browser tool calls.
   Website sign-out is separate; your existing login can remain available to you.

The agent receives an approval result, not a password, OTP, or cookie handle.
This flow adds no credential vault, provider setup, or new browser container. It
uses the existing local, Docker, or remote browser workspace selected for the chat.
Public browsing and older credential tools retain their existing behavior.

## Access boundary

Approval permits reading, typing, clicking, and navigating in the connected
browser session for up to 30 minutes. It is browser-session access, not a website
OAuth scope or a technical restriction to particular business operations. The
purpose informs the agent's task; existing action approval rules still apply.
The app relies on the user's confirmation of successful sign-in, since websites
do not provide a universal way to verify authenticated state.

While waiting, cancelled, revoked, or expired, browser tool leases cannot silently
restore access, even with auto-approval enabled. A consent-required marker
containing no credentials makes restart and workspace eviction require a fresh
approval. Revocation invalidates late approvals. The next action is blocked;
already completed actions cannot be undone and an in-flight action may finish
before the browser workspace lock is released.

This is a human handoff within the existing execution environment, not a security
sandbox for all tools. Independently authorized shell/computer tools, browser
profiles, preview frames, and website session storage keep their existing trust
boundary. The agent is instructed not to bypass the handoff or extract cookies.
Use an isolated execution environment when stronger separation is required.

## Validation

`tests/test_secure_login_flow.py` exercises the actual tool registration and
approval gate, including real Chromium with a synthetic sign-in/MFA page.
It covers pause, resume, permitted work, completion, cancellation, expiry,
restart, and revocation during pending approval. The WebUI tests cover the
browser-control API, confirmation card, and existing browser controls. No real
account credentials or external identity-provider calls are used by these tests.
