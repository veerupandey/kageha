# Kageha Browser Runtime (`kageha-browser`)

Local Rust browser daemon providing authenticated CDP control, live screencast frames, interactive human panel input, and headless browsing for Kageha.

See [docs/BROWSER.md](../../docs/BROWSER.md) for the full architecture and [STANDALONE.md](STANDALONE.md) for standalone HTTP deployment.

## Capabilities

- **Headless Pool (`headless_exec`, `headless_capture`):** Lazy shared headless Chromium with ephemeral incognito `BrowserContext`s for fast parallel subagents, scheduled jobs, and unattended work.
- **Private Kageha Browser (`--persist-private on`):** Isolated per-chat Chromium profile managed by a detached keeper process. On interactive desktops (macOS/Linux with display), Private Chromium launches headed-but-hidden so the user can 1-click **Open Window** with full live DOM/form/2FA state preserved, and hides again on **Hand Back**. Automatically falls back to `--headless` in CI, SSH, display-less Linux, or when `KAGEHA_PRIVATE_BROWSER_HEADLESS=1`.
- **Signed-In Personal Browsers (`switch_profile`):** Attaches over loopback CDP (`127.0.0.1` / `localhost`) to Chrome, Comet, Brave, Arc, Edge, or other Chromium forks without restarting the browser or closing existing tabs.
- **Native-Feeling Interactive Panel (`panel_action`, `preview_tab`):** Raw CDP `mouseWheel` scrolling, frame-locked pointer mapping, clipboard `copy`/`cut` sync + editing shortcuts (`selectAll`, `copy`, `cut`, `paste`, `undo`, `redo`), and explicit `select_tab(activate: true)` window activation.
- **Vault Secret Isolation (`direct_secret`):** Fills vault credentials and verified email OTPs directly on HTTPS tabs without exposing secret values to chat or model context.

## Build & Test

Build and test in a separate target directory so a running Kageha instance is unaffected:

```sh
CARGO_TARGET_DIR=/tmp/kageha-browser-dev-target cargo build --locked -p kageha-browser
CARGO_TARGET_DIR=/tmp/kageha-browser-dev-target cargo test --locked -p kageha-browser
```

Run end-to-end live Chromium regressions from the repository root:

```sh
scripts/check_browser_regressions.sh
```

## Running Manually

```sh
DEV_BROWSER_ROOT="$(mktemp -d /tmp/kageha-browser-dev.XXXXXX)"
/tmp/kageha-browser-dev-target/debug/kageha-browser \
  --state-dir "$DEV_BROWSER_ROOT/state" \
  --instance-id browser-rust-dev \
  --application-id kageha-browser-dev \
  --chromium "/absolute/path/to/Chromium" \
  --standalone on \
  --persist-private on
```

State directories must be absolute, private (`0700`), and owned by the current user.

## Protocol & Limits

Control messages use UTF-8 NDJSON over a user-private Unix domain socket (`protocol/schema.json`).

- **Message size:** 64 KiB control envelope; binary frames/screenshots sent via `preview_tab`, `capture_tab`, `headless_capture`.
- **Connections:** 16 concurrent clients, 16,384 requests per connection, 60-second read-idle timeout (advertised in the `handshake` reply).
- **Tab cap:** Up to 32 managed tabs per browser profile.
- **Control leases:** Exclusive `claim_control` / `release_control` fencing (60s panel leases, up to 1-hour durable leases for native window takeover).
- **Non-activating automation:** Agent steps (`direct_exec`), screencasting, and layout updates never call `Page.bringToFront` on headed Private or external browsers. Only explicit human window activation (`select_tab` with `activate: true`) raises a browser window.
