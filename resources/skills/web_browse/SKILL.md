---
name: web_browse
description: Read public web pages and control headless, private, or signed-in browsers for dynamic or authenticated pages.
---

# Web browsing

- Use `web_search` to find URLs and `web_fetch` for fast static HTTP reads.
- Use `browser` for dynamic, interactive, or signed-in pages (and `kageha browser` from `shell` for multi-page scripts or workspace file workflows).
- Choose `mode` based on the task: `headless` for fast ephemeral background work, `private` for isolated browsing visible in the Browser panel, or `signed_in` / a named browser (`chrome`, `comet`, `safari`, `brave`, `arc`, `edge`, etc.) when account access is needed.
- Respect active user takeover in the Browser panel, verify observed results before claiming success, and use `browser_secret` (when available) for vault passwords or email OTPs.
