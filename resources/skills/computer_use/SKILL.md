---
name: computer_use
description: Native macOS desktop control through the unified `computer` tool.
triggers:
  - computer_use
  - macos
  - desktop app
  - native app
  - calculator
  - textedit
  - finder
  - kageha computer
  - ax tree
  - phone call
  - dial
  - facetime
  - video call
  - voice call
  - iphone mirroring
  - whatsapp call
  - voip
allowed-tools: computer ask_human
---

# computer_use

Control native macOS apps directly with the unified `computer` tool. For web browsing (including signed-in Comet, Chrome, or Safari), prefer the `browser` tool over CDP first; use `computer` for native apps or desktop UI.

## Quick reference

1. **Discover / launch apps**
   - List running apps & windows: `computer(action="status", op="apps")`
   - Launch an app by bundle ID: `computer(action="act", op="launch_app", bundle_id="com.apple.Notes")`
   - Check macOS permissions: `computer(action="status", op="permissions")`

2. **Observe a window (gets `observation_id`, AX elements, and screenshot)**
   - By app name or bundle ID (auto-picks the best on-screen window):
     `computer(action="observe", app="Calculator")`
   - Or by explicit `pid` + `window_id`:
     `computer(action="observe", pid=1234, window_id=56)`
   - Read-only view without acquiring a lease: `computer(action="observe", op="inspect", app="Calculator")`
   - Defaults to `mode="foreground"` on macOS so active windows work immediately without extra ceremony.

3. **Act (each action consumes the current `observation_id`)**
   - Single action:
     `computer(action="act", observation_id="...", method="click", args={"element_token": "e1"})`
     or coordinates: `args={"x": 420, "y": 180}`
   - Common `method` values:
     - `click` (`element_token` or `x`, `y`, optional `button`, `count`)
     - `set_value` (`element_token`, `value`) — best for native editable fields
     - `type_text` (`text`)
     - `press_key` (`key`, e.g. `"Return"`, `"Command+L"`, `"Escape"`)
     - `paste` (`text`)
     - `scroll` (`direction`: `"up"|"down"|"left"|"right"`, `amount`)
     - `drag` (`from_x`, `from_y`, `to_x`, `to_y`)
     - `focus_window` (`{}`)
   - Batch multiple deterministic steps:
     `computer(action="act", op="execute_batch", observation_id="...", steps=[{"method": "click", "args": {"element_token": "e1"}}, {"method": "type_text", "args": {"text": "hello"}}])`
   - Release lease when finished: `computer(action="release")`

## Practical guidance

- Prefer `element_token` refs from the latest observation over raw coordinates when AX elements are present; fall back to coordinates from the screenshot when AX is sparse.
- Re-observe after UI changes so element refs stay fresh; never invent refs or claim an unverified result.
- Respect explicit user takeover in the Computer panel; pause if the user clicks **Take Over**.
- Never type passwords, MFA codes, or bypass OS permission prompts — ask the user to handle those directly.
