---
name: canvas-ui
description: Canvas blocks in Kageha's panel or inline chat, including themeable sandboxed HTML.
---

# Canvas UI

`canvas` stores a board in the right panel (`surface: "panel"`, default) or a widget in the reply (`surface: "inline"`). Actions are `set`, `upsert`, `patch`, `remove`, `clear`, `focus`, and `inspect`; blocks have stable `id`s.

Use `canvas(action: "inspect", surface?, branch?, turn_id?, ids?, include?: ["source","state","bindings"])` to read back the current board manifest, HTML source, saved user widget state, or declared bindings without guessing after compaction or user edits. To patch an earlier inline widget, pass `surface: "inline"` with its `turn_id`.

Layouts are `bento`, `stack`, `grid`, `freeform`, and `stage`. Grid placement uses `col`, `row`, `colSpan`, and `rowSpan` on a 12-column grid. Spatial `freeform` mode positions cards freely on a scrollable 2D board with `layout: {mode: "freeform", width, height}` and per-block `placement: {x, y, w, h, z}` — users can drag and resize cards on touchscreens or desktop, and `canvas(action: "inspect")` returns the updated `layout` and `placement`. Stage fills the panel with its primary block. `panel: {size: "compact" | "default" | "wide" | "fullscreen", open: true}` controls the panel.

Block types are `markdown`, `kpi`, `table`, `chart`, `image`, `code`, `callout`, `actions`, `html`, and `controls`. Lists, steps, timelines, key/value pairs, and links fit in Markdown. HTML supports custom layouts, SVG, Canvas2D, WebGL, and interactive apps.

## HTML

`data: {html, height?, maxHeight?, autoHeight?, actions?, assets?, state?, bindings?}` renders in an opaque-origin sandbox (`connect-src 'none'`, no external scripts or localhost fetches/navigation — use `data.bindings` for live local data instead of probing or bypassing the sandbox) with automatic height measurement. Inline widgets measure content height; fixed viewport heights such as `100vh` feed back into that measurement.

Theme variables are injected into HTML:
- Surfaces: `--bg`, `--bg-subtle`, `--surface`, `--surface-elevated`, `--surface-hover`
- Borders: `--border`, `--border-strong`
- Text: `--text`, `--text-secondary`, `--text-muted`
- Color: `--accent`, `--accent-soft`, `--success`, `--warning`, `--danger`, `--chart-1` through `--chart-5`
- Fonts: `--font-sans`, `--font-mono`

Canvas/WebGL code can read these with `getComputedStyle(document.documentElement)`; `themechange` fires on `window` when the theme changes.

HTML blocks can load HTTPS images/fonts directly (except when `bindings` are attached, which locks CSP to local/inline resources only so bound data cannot leak); local workspace images can be referenced by relative path (e.g. `outputs/x.png`) and are resolved automatically.

Declared assets (`assets: [{key: "before", path: "outputs/before.png"}]`) are also available at `window.kagehaCanvas.assets.before`.

## Two-way widget state & live data bindings

- **Persistent state:** Provide optional initial JSON in `data.state` (<= 32 KiB). Inside HTML, read `window.kagehaCanvas.state`, listen for `window.addEventListener("statechange", e => ...)`, and persist user interactions with `window.kagehaCanvas.saveState(nextState)` (alias `setState`). Saved state persists across reloads, survives non-state patches, stays independent when pinned as an app, and is visible on the next turn (or via `canvas(action: "inspect")`). Send `state: null` in a patch to reset saved state.
- **Read-only local bindings:** Declare up to 4 optional `data.bindings` entries to refresh live local data with zero LLM roundtrips:
  - `{key: "metrics", kind: "file", path: "outputs/metrics.json"}` (visible, non-sensitive UTF-8/JSON files inside the session workspace)
  - `{key: "notes", kind: "knowledge", kb_id: "research", query: "Q4 revenue", limit: 5}` (authorized workspace Knowledge Base search)
  Inside HTML, read `window.kagehaCanvas.data`, check `window.kagehaCanvas.dataErrors`, listen for `datachange`, or call `window.kagehaCanvas.refreshData()` (up to 120 refreshes / 60s per chat, supporting 1s live polling).

## Touch & desktop scenes

- **Touchscreen drag-and-drop inside custom HTML widgets:** Always use `PointerEvents` (`pointerdown`/`pointermove`/`pointerup` + `setPointerCapture`) with `touch-action: none` on draggable elements/handles (avoid mouse-only HTML5 `draggable`), and keep touch targets at least 44×44 CSS px.
- **Full-screen & window-pinned AR desktop scenes (macOS):** Project custom Canvas2D/SVG/WebGL/sci-fi HUD animations over the desktop via `overlay_draw(shape: "html", presentation: "scene", fullscreen: true, ttl_ms)`. To lock a transparent AR visor directly onto an app window (IDE, browser, PDF, Figma) so it moves, resizes live without reloading, and hides when occluded, pass `window_id` + `fit_window: true` with `presentation: "scene"`. Scenes are borderless, transparent, click-through, and sandboxed with strict inline CSP.

## Controls and actions

`actions` contains `buttons: [{id, label, style?}]`. HTML declares the same buttons in `data.actions`; `window.kagehaCanvas.setPayload(actionId, data)` sets their JSON payload, and `window.kagehaCanvas.action(actionId)` highlights the matching host button. A user click sends the action and payload to the conversation.

`controls` contains `actionId`, optional `submitLabel`, and `fields: [{id, type, label, value?, options?, min?, max?, step?, placeholder?}]`. Field types are `select`, `toggle`, `range`, `text`, and `segmented`.

`ui(action: "open", surface: "files", path: "...", line: 42)` opens a file; `ui(action: "layout", panel_size: "wide", sidebar: "collapse")` changes the workspace panels.

## Zero-Latency Living Apps (Pinned Apps)

When building a Canvas micro-app meant to be pinned via **Keep as App**, you can attach deterministic **zero-LLM direct actions** to `html` block `actions` (or `actions` block `buttons`) so user clicks run locally in ~20ms without waking an LLM:

- `kind: "state_patch"` — merges the button/widget JSON payload directly into the pinned app's persisted widget state (`~2ms`).
- `kind: "local_script"` — declare `script: "scripts/toggle.py"` (safe workspace `.py`, `.mjs`, `.js`, or `.sh` path). At pin time Kageha locks the script's SHA-256 digest; clicking runs it confined inside `ProcessSandbox` (network off, JSON payload on stdin, 10s limit). Return JSON `{ "data": ..., "state": ..., "alert": { "severity": "info|warning|high", "title": "...", "summary": "...", "dedupe_key": "..." } }` on stdout to update the widget and optionally emit a cooldown-deduped alert.
- `kind: "kb_sync"` — declare `kb_id` and `source_id` to resync a Knowledge Base source immediately.

Inside an `html` widget on a pinned app, calling `window.kagehaCanvas.action(actionId, payload)` executes a declared `kind` action immediately, delivers `{ actionId, ok, instant, elapsedMs, data, state }` to `window.kagehaCanvas.onActionResult(fn)` (and the `actionresult` event), and automatically refreshes declared live `bindings`.

## Zero-Cost Event Reflexes (Unattended Local Checks)

To let a pinned app monitor local state at zero LLM cost and wake Kageha only when something real changes:
- Mark the `local_script` check action with `read_only: true` on the block's `actions` array (never attach a mutating button as a reflex).
- Background probes run strictly read-only (`network: false`, workspace read-only, ephemeral `$TMPDIR` writable, SHA-256 verified, 10s timeout) with `{ "mode": "probe", "surface_id", "block_id", "action_id" }` on stdin.
- Emit strict JSON on stdout:
  - Normal/clear: `{ "data": { ... }, "alert": null }` (optional `"fresh_at": <unix_secs>, "max_age_secs": 900` or `"stale": true` to guard against stale data).
  - Actionable incident: `{ "data": { ... }, "alert": { "severity": "info|warning|high|critical", "title": "...", "summary": "...", "dedupe_key": "stable-incident-id" } }`. Keep `dedupe_key` stable across changing counts/timestamps so one ongoing incident wakes Kageha once and rearms only after two consecutive clear checks.
- Register the reflex with `event_trigger(action: "create", kind: "app_alert", name, target: surface_id, block_id, action_id, cadence_secs: 300, cooldown_secs: 300, instruction, notify?: ["inbox", "telegram"])`. Reflex turns reply `SILENT_OK` when no user attention is needed.
