---
name: browser-interaction
description: Control headless, private, or signed-in browsers (Chrome, Comet, Safari, Brave, Arc, Edge, or any Chromium browser) via the lean `browser` tool and `kageha browser` shell CLI.
---

# Browser interaction

## Modes & autonomous switching

- `browser(action="status")` lists the active mode, open tabs, and all discovered signed-in browsers (Chromium CDP and macOS Safari/AppleScript).
- Pass `mode` on any call to switch freely:
  - `headless`: fast ephemeral incognito Chromium with zero impact on the right Browser panel (default for subagents and unattended runs).
  - `private`: persistent isolated per-chat Chromium streamed live in the right Browser panel (default for interactive WebUI chats).
  - `signed_in` or a specific browser id (`chrome`, `comet`, `safari`, `brave`, `arc`, `edge`, `vivaldi`, `dia`, `chromium`, etc.): uses the user's authenticated browser.
- `tab` with `tab_op="open"` always opens a fresh tab so existing user tabs are never overwritten unless you explicitly target a tab handle.

## Five primitives (`browser` tool & `kageha browser` in `shell`)

1. `status` — inspect active mode, tabs, and discovered signed-in browsers.
2. `tab` (`open` | `navigate` | `select` | `close` | `list`) — manage tabs.
3. `observe` (`url?`, `screenshot?`) — compact DOM snapshot tagging interactive controls with `e1`, `e2`, ...; pass `screenshot: true` to save an artifact for `view_image`.
4. `run` (`url?`, `js` | `cdp` | `input`) — run standard in-page JavaScript (`document`, `fetch`, `async/await`), page-scoped CDP (`cdp: {method, params}` on Chromium), or direct input (`click`, `fill`, `press`, `scroll`, `upload`) without `observation_id` ceremony. Use `js` or `cdp` for select, check, hover, and drag.
5. `handoff` (`reason`) — pause cleanly when a human must solve a CAPTCHA, 2FA, or manual sign-in; always call this for remote browser control instead of telling the user to use a local Chrome window or localhost CDP port.

For multi-page loops, scraping, or workspace file I/O, call `kageha browser ...` from `shell` (bash, Python, or Node) — it routes through `.kageha/api.sock` to the exact same handler and respects active user takeover.

## Safari, non-CDP Chromium & secrets

- Chromium browsers prefer CDP (`chrome://inspect/#remote-debugging` or `--remote-debugging-port`) for full CDP + live Browser panel preview, falling back to macOS AppleScript/JXA if CDP is not enabled.
- Safari uses macOS AppleScript/JXA. If *"Allow JavaScript from Apple Events"* is disabled, tabs/navigation/screenshots still work and `computer_observe`/`computer_execute` (via `discover_capabilities`) can control the window visually.
- When `browser_secret` is available, use it for vault passwords and mailbox OTP codes so raw secrets never enter chat or artifacts.
