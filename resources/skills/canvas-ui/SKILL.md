---
name: canvas-ui
description: Canvas blocks in Kageha's panel or inline chat, including themeable sandboxed HTML.
---

# Canvas UI

`canvas` stores a board in the right panel (`surface: "panel"`, default) or a widget in the reply (`surface: "inline"`). Actions are `set`, `upsert`, `patch`, `remove`, `clear`, and `focus`; blocks have stable `id`s.

Layouts are `bento`, `stack`, `grid`, and `stage`. Grid placement uses `col`, `row`, `colSpan`, and `rowSpan` on a 12-column grid. Stage fills the panel with its primary block. `panel: {size: "compact" | "default" | "wide" | "fullscreen", open: true}` controls the panel.

Block types are `markdown`, `kpi`, `table`, `chart`, `image`, `code`, `callout`, `actions`, `html`, and `controls`. Lists, steps, timelines, key/value pairs, and links fit in Markdown. HTML supports custom layouts, SVG, Canvas2D, WebGL, and interactive apps.

## HTML

`data: {html, height?, maxHeight?, autoHeight?, actions?, assets?}` renders in an opaque-origin sandbox with automatic height measurement. Inline widgets measure content height; fixed viewport heights such as `100vh` feed back into that measurement.

Theme variables are injected into HTML:
- Surfaces: `--bg`, `--bg-subtle`, `--surface`, `--surface-elevated`, `--surface-hover`
- Borders: `--border`, `--border-strong`
- Text: `--text`, `--text-secondary`, `--text-muted`
- Color: `--accent`, `--accent-soft`, `--success`, `--warning`, `--danger`, `--chart-1` through `--chart-5`
- Fonts: `--font-sans`, `--font-mono`

Canvas/WebGL code can read these with `getComputedStyle(document.documentElement)`; `themechange` fires on `window` when the theme changes.

HTML blocks can load HTTPS images/fonts directly; local workspace images can be referenced by relative path (e.g. `outputs/x.png`) and are resolved automatically.

Declared assets (`assets: [{key: "before", path: "outputs/before.png"}]`) are also available at `window.kagehaCanvas.assets.before`.

## Controls and actions

`actions` contains `buttons: [{id, label, style?}]`. HTML declares the same buttons in `data.actions`; `window.kagehaCanvas.setPayload(actionId, data)` sets their JSON payload, and `window.kagehaCanvas.action(actionId)` highlights the matching host button. A user click sends the action and payload to the conversation.

`controls` contains `actionId`, optional `submitLabel`, and `fields: [{id, type, label, value?, options?, min?, max?, step?, placeholder?}]`. Field types are `select`, `toggle`, `range`, `text`, and `segmented`.

`ui(action: "open", surface: "files", path: "...", line: 42)` opens a file; `ui(action: "layout", panel_size: "wide", sidebar: "collapse")` changes the workspace panels.
