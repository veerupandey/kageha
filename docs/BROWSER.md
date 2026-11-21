# Kageha Browser Architecture

Kageha exposes a lean, autonomous browser surface built around minimal primitives, zero `observation_id` ceremony, and full autonomy to switch between `headless`, `private`, and signed-in browsers.

## Three browser modes

| Mode | Runtime | Panel visibility | Default surface |
| --- | --- | --- | --- |
| `headless` | Lazy shared headless Chromium pool in `kageha-browser` with ephemeral incognito `BrowserContext`s (`<50ms` start, parallel-safe) | Zero panel impact | Subagents, scheduled jobs, and unattended runs |
| `private` | Persistent isolated per-chat Chromium profile in `kageha-browser` | Streamed live in the right **Browser** panel with user takeover | Interactive WebUI chats |
| `signed_in` / `<browser_id>` | Zero-install tiered bridge: **CDP** (`DevToolsActivePort` / `--remote-debugging-port` / env) → **macOS AppleScript/JXA** (Safari + running non-CDP Chromium) → `kageha-computer` AX fallback | Live panel stream (CDP) or active-tab/screenshot preview (JXA) | Any task needing the user's authenticated sessions |

## Lean agent surface

Interactive chats expose **1 primary browser tool** (plus **1 conditional secret tool** only when the credential vault or a connected verification mailbox is configured):

1. **`browser`** — 5 orthogonal primitives:
   - `status`: active mode, open tabs, and all discovered signed-in browsers.
   - `tab` (`open`, `navigate`, `select`, `close`, `list`): `open` always creates a new tab so existing user tabs are never overwritten unless explicitly targeted.
   - `observe` (`url?`, `screenshot?`): compact DOM/interactive snapshot (`e1`, `e2`, ...) plus optional viewport/window screenshot artifact for `view_image`.
   - `run` (`url?`, `js` | `cdp` | `input`): direct in-page JavaScript, page-scoped CDP, or real browser input (`click`, `fill`, `select_option`, `check`, `press`, `type`, `scroll`, `mouse`, `upload`).
   - `handoff` (`reason`): pauses cleanly when a person must complete a CAPTCHA, 2FA, or manual sign-in.
2. **`kageha browser ...` in `shell`** — Kageha's embedded `kageha` CLI shim (`crates/kageha-workspace/src/api_cli.rs`) routes `kageha browser status|tab|observe|run|handoff|--raw` over the chat's turn-scoped Unix socket (`.kageha/api.sock` + `.kageha/api-token`, auto-revoked on turn end) straight into the same Rust handler. Scripts in bash, Python, or Node get unlimited cross-page loops and workspace file I/O while honoring active user takeover, tab hygiene, and Safari Apple Events outside Seatbelt.
3. **`browser_secret` (conditional)** — vault password and mailbox OTP fill boundary so raw secrets never enter model context or chat transcripts.

## Universal signed-in browser discovery

`kageha-execution/src/browser_client/profiles.rs` discovers signed-in browsers automatically (read-only, never restarts browsers):

- **Explicit env overrides:** `KAGEHA_BROWSER_ENDPOINTS` (JSON map or `id=url,...`), plus `KAGEHA_CHROME_CDP_ENDPOINT` and `KAGEHA_COMET_CDP_ENDPOINT`.
- **Chromium `DevToolsActivePort`:** Scans Chrome, Chrome Canary/Beta, Comet, Brave, Arc, Microsoft Edge, Vivaldi, Opera, Dia, Helium, Chromium, and custom Chromium forks (works natively with Chrome 136+'s `chrome://inspect/#remote-debugging`).
- **Debug-port processes:** Discovers any running Chromium browser with `--remote-debugging-port` (ignoring helpers and Kageha's own private Chromium).
- **macOS AppleScript/JXA (Tier 2):** Discovers Safari (`/Applications/Safari.app`) and running non-CDP macOS Chromium browsers. For Safari DOM/JS execution, enable *Safari → Settings → Developer → Allow JavaScript from Apple Events* once; tab listing, navigation, screenshots, and `kageha-computer` visual control remain available even when disabled.

## Security & takeover invariants

- Switching modes and running browser actions require no approval popups on interactive turns.
- Opening a URL always creates a new tab; existing user tabs are untouched unless explicitly selected by handle. Parallel subagents each claim their own tab handle and can stream or hand off tabs independently, while idle private Chrome keepers are automatically evicted on an LRU schedule when idle (`15m`) or at capacity.
- While the user actively holds browser control in the right **Browser** panel (`Take control` / taken handoff), visual mutations pause cleanly while `status`, `observe`, and `mode="headless"` keep working.
- CDP endpoints are strictly restricted to loopback (`127.0.0.1` / `localhost`). Detaching or shutting down Kageha never closes the user's external browser.
- Structured workflows and caller-pinned `browser_constraints` continue to support legacy workflow tools and `browser_read_script`.

## Browser checks

Run the workspace and browser tests:

```sh
cargo test --locked -p kageha-execution -- browser_client
cargo test --locked -p kageha-workspace -- api_cli
CARGO_TARGET_DIR=/tmp/kageha-browser-dev-target cargo test --locked -p kageha-browser
cargo test --locked -p kageha-core -- policy
cargo test --locked -p kageha-loop -- lean_browser macos_browser ui_prompt ui_prompt_budget web_browser ui_connector_api
scripts/check_browser_regressions.sh
```

The browser daemon lives in [`crates/kageha-browser`](../crates/kageha-browser/README.md).
