# Kageha Browser Architecture

Kageha provides a unified, lean browser architecture for both autonomous agent execution and seamless human control across **Private Kageha Browser**, **Chrome**, **Comet**, Brave, Arc, Edge, and **Safari**.

## Three Browser Modes

| Mode | Runtime | Human Control | Default Surface |
| --- | --- | --- | --- |
| `headless` | Lazy shared headless Chromium pool in `kageha-browser` with ephemeral incognito `BrowserContext`s (`<50ms` start, parallel-safe) | Background only (zero panel impact) | Subagents, scheduled jobs, and unattended runs |
| `private` | Persistent isolated per-chat Chromium profile (`--persist-private on`). Launches **headed-but-hidden** on interactive macOS/Linux desktops; falls back to `--headless` in CI, SSH, display-less Linux, or `KAGEHA_PRIVATE_BROWSER_HEADLESS=1` | Smooth in-panel live canvas **or** 1-click **Open Window** (unhides exact Chromium PID preserving live DOM/form/2FA state; hides again on **Hand Back**) | Interactive WebUI chats |
| `signed_in` / `<browser_id>` | Zero-install tiered bridge: **CDP** (`DevToolsActivePort` / `--remote-debugging-port` / env) → **macOS AppleScript/JXA** (Safari + running non-CDP Chromium) → `kageha-computer` AX fallback | Live panel stream + 1-click **Switch to \<Browser\>** (CDP), or native-first snapshot + **Switch to Safari** / **Hand Back** (JXA) | Any task needing the user's authenticated sessions |

## Seamless Human Control

- **In-Panel Control (`LiveInspector.tsx` + `/browser/live-ws` + `/browser/ws`):**
  - **Smooth scrolling:** rAF-coalesced wheel events with `ws.bufferedAmount` backpressure mapped directly to raw CDP `Input.dispatchMouseEvent(type: "mouseWheel")`, preserving trackpad inertia, horizontal scroll, zoom modifiers, and nested scroll containers.
  - **Accurate clicks & typing:** Frame-locked `(bindingId, targetId, width, height)` geometry sent before every JPEG frame; queued keystrokes during `autoTake` so zero opening characters are dropped; hidden `<textarea>` IME/clipboard bridge for dead-keys, CJK/accented input, native `Cmd/Ctrl+V` paste, and `Cmd/Ctrl+C/X` clipboard sync; CDP editing commands (`selectAll`, `copy`, `cut`, `paste`, `undo`, `redo`).
- **1-Click Native Window Takeover:**
  - Toolbar **Browser Switcher** switches between Private, Chrome, Comet, Safari, and other discovered browsers.
  - Clicking **Open Window** (Private) or **Switch to \<Browser\>** (Chrome/Comet/Safari/etc.) acquires a durable takeover lease (1-hour TTL, never auto-returned while the Kageha tab is backgrounded), clears panel viewport emulation, activates the exact tab, and brings the real browser window to the front.
  - Clicking **Hand Back** returns control to the agent, re-hides the Private Chromium window (if Private), refreshes the snapshot (if Safari), and notifies the waiting turn.

## Lean Agent Surface

Interactive chats expose **1 primary browser tool** (plus **1 conditional secret tool** only when the credential vault or a connected verification mailbox is configured):

1. **`browser`** — 5 orthogonal primitives:
   - `status`: active mode, open tabs, and all discovered signed-in browsers.
   - `tab` (`open`, `navigate`, `select`, `close`, `list`): `open` always creates a new tab so existing user tabs are never overwritten unless explicitly targeted.
   - `observe` (`url?`, `screenshot?`): compact DOM/interactive snapshot (`e1`, `e2`, ...) plus optional viewport/window screenshot artifact for `view_image`.
   - `run` (`url?`, `js` | `cdp` | `input`): direct in-page JavaScript, page-scoped CDP, or real browser input (`click`, `fill`, `select_option`, `check`, `press`, `type`, `scroll`, `mouse`, `upload`).
   - `handoff` (`reason`): pauses cleanly when a person must complete a CAPTCHA, 2FA, or manual sign-in.
2. **`kageha browser ...` in `shell`** — Kageha's embedded `kageha` CLI shim (`crates/kageha-workspace/src/api_cli.rs`) routes `kageha browser status|tab|observe|run|handoff|--raw` over the chat's turn-scoped Unix socket (`.kageha/api.sock` + `.kageha/api-token`, auto-revoked on turn end) straight into the same Rust handler.
3. **`browser_secret` (conditional)** — vault password and mailbox OTP fill boundary so raw secrets never enter model context or chat transcripts.

## Universal Signed-In Browser Discovery

`kageha-execution/src/browser_client/profiles.rs` discovers signed-in browsers automatically (read-only, never restarts browsers):

- **Explicit env overrides:** `KAGEHA_BROWSER_ENDPOINTS` (JSON map or `id=url,...`), plus `KAGEHA_CHROME_CDP_ENDPOINT` and `KAGEHA_COMET_CDP_ENDPOINT`.
- **Chromium `DevToolsActivePort`:** Scans Chrome, Chrome Canary/Beta, Comet, Brave, Arc, Microsoft Edge, Vivaldi, Opera, Dia, Helium, Chromium, and custom Chromium forks (works natively with Chrome 136+'s `chrome://inspect/#remote-debugging`).
- **Debug-port processes:** Discovers any running Chromium browser with `--remote-debugging-port` (ignoring helpers and Kageha's own private Chromium).
- **macOS AppleScript/JXA (Tier 2):** Discovers Safari (`/Applications/Safari.app`) and running non-CDP macOS Chromium browsers.

## Security & Takeover Invariants

- Opening a URL always creates a new tab; existing user tabs are untouched unless explicitly selected by handle.
- While the user actively holds browser control (in-panel or native window, across both CDP and Safari/AppleScript), visual mutations pause cleanly with `browser_user_control` until **Hand Back**, while `status`, `observe`, and `mode="headless"` continue working.
- Ordinary agent steps and screencasting never steal desktop focus on headed Private or external browsers.
- CDP endpoints are strictly restricted to loopback (`127.0.0.1` / `localhost`). Detaching or shutting down Kageha never closes the user's external browser.
- Approval policy (`crates/kageha-core/src/policy/classes.rs`) classifies mutating `"browser"` actions on checkout, account-settings, and submit targets as `Payment`, `AccountChange`, and `FormSubmit`.

## Verification

```sh
cargo test --locked -p kageha-core -- policy
cargo test --locked -p kageha-execution -- browser_client
cargo test --locked -p kageha-workspace -- api_cli
CARGO_TARGET_DIR=/tmp/kageha-browser-dev-target cargo test --locked -p kageha-browser
cargo test --locked -p kageha-loop -- lean_browser macos_browser ui_prompt ui_prompt_budget web_browser ui_connector_api ui_read_cache
cd frontend && npm test -- --run && npm run build
scripts/check_browser_regressions.sh
```

The browser daemon lives in [`crates/kageha-browser`](../crates/kageha-browser/README.md).
