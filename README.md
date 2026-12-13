# Kageha

**A lean, self-hosted Rust AI agent workspace built for real autonomous work you can watch, steer, and verify.**

Give Kageha a complex task and watch it work across live parallel browser tabs, terminal commands, native desktop control, remote SSH hosts, and interactive previews — all from one local workspace. Take over any browser tab or desktop window for sign-ins or 2FA, answer inline questions (with custom text input), hand control back, and keep every file, memory note, and artifact in the thread.

Created and maintained by [Rakesh Pandey](https://github.com/veerupandey).

[Demo](#live-demo) · [Quick start](#quick-start) · [Capabilities](#capabilities) · [Architecture](#architecture) · [Build from source](#build-from-source) · [Docs](#documentation)

---

## Live demo

**Real end-to-end multi-surface run powered by `GPT-6.3-Astra` + Nano Banana 3.0 artwork (zero errors):**

![Kageha live multi-surface demo: structured inline questions with Other write-in, parallel browser research, live browser self-verification, Nano Banana 3.0 artwork, and playable Piano & Ear-Training Studio in Preview](docs/assets/kageha-demo.gif)

[Watch full-resolution MP4 (1440×900)](docs/assets/kageha-demo.mp4) · [Full-size hero screenshot](docs/assets/kageha-hero.png)

**What happens in this single run:**
1. **Inline clarification with custom `Other` write-in** — Kageha asks two structured preference questions (*Musical Style* & *Focus Mode*); choosing **Other** and typing *"Neo-Soul & Modern Jazz"* resumes execution live in-turn.
2. **Parallel multi-tab browser research** — Opens MDN Web Audio API and equal-temperament piano frequency references in live browser tabs with full **Take Over** support.
3. **Autonomous browser self-verification** — Builds the 25-key **Nocturne Piano & Ear-Training Studio** embedding the Nano Banana 3.0 artwork, opens it in Kageha's Private Browser, and clicks keys (`C4`) to verify live audio synthesis and zero console errors.
4. **Interactive Preview & deliverables** — Opens the playable studio edge-to-edge in **Preview** (3 synth voices, live cyan oscilloscope, 5 interactive jazz chords, and Ear Trainer) alongside downloadable `piano-studio.html`, `music-theory-guide.md`, and `chord-progressions.csv`.

| 1. Inline Question + `Other` Write-In | 2. Autonomous Browser Self-Verification | 3. Playable Studio in Live Preview |
| :---: | :---: | :---: |
| [![Inline question card with Other write-in](docs/assets/kageha-demo-question.png)](docs/assets/kageha-demo-question.png) | [![Agent clicking piano key in live browser](docs/assets/kageha-demo-verify.png)](docs/assets/kageha-demo-verify.png) | [![Nocturne Piano Studio in live Preview](docs/assets/kageha-hero.png)](docs/assets/kageha-hero.png) |

---

## Quick start

### Option 1 — Prebuilt release (recommended)

1. **Download the release** for your platform from [Kageha releases](https://github.com/veerupandey/kageha/releases) (`kageha-macos-arm64.dmg` / `kageha-macos-arm64.tar.gz` for Apple silicon, or `kageha-linux-x64.tar.gz` for Ubuntu 24.04 x64).
2. **Start Kageha:**
   - **macOS `.dmg`:** Drag **Kageha** to **Applications** and open it. Kageha launches the workspace in your browser and copies your local access token.
   - **macOS `.tar.gz`:** Extract the archive and double-click **Start Kageha.command** (or run `./start open` in Terminal).
   - **Linux x64:** Extract the archive and run `./start open` (desktop) or `./start` (headless server), then run `./start token` to print your local sign-in token.
3. **Connect a model provider** in **Settings → Models** (ChatGPT / Codex CLI, OpenAI, Anthropic, Gemini, or any OpenAI/Anthropic-compatible local or hosted endpoint) and send your first prompt.

See [docs/SETUP.md](docs/SETUP.md) for checksum verification, headless setup, and macOS Privacy & Security permissions.

### Option 2 — Build from source

Requires stable **Rust** (`cargo`), **Node.js 24** (`npm`), **Git**, and **OpenSSL** (plus Xcode Command Line Tools on macOS for native Computer Use).

```sh
# 1. Build native binaries (include --features computer on macOS; on Linux also build kageha-computer)
cargo build --locked --release -p kageha-loop --features computer --bin kageha --bin kageha-loop
cargo build --locked --release -p kageha-browser --bin kageha-browser
# Linux desktop only:
# cargo build --locked --release -p kageha-computer --bin kageha-computer

# 2. Build the Web UI
npm --prefix frontend ci
npm --prefix frontend run build

# 3. Or package a self-contained relocatable archive in dist/
scripts/package_release.sh
```

To run directly from a source checkout during development:

```sh
scripts/start_webui.sh start
```

The workspace listens on `http://127.0.0.1:8788` and writes its sign-in token to `.kageha/rust-webui/server.token`. Stop it with `scripts/start_webui.sh stop`.

---

## Capabilities

| Surface | What it does |
| --- | --- |
| **Autonomous agent loop** | Executes multi-step tasks in Rust (`kageha-loop` + `kageha-runtime`), tracks live task plans, recovers from routine failures, and pauses only at real human boundaries. |
| **Parallel multi-tab browser** | Runs `headless`, `private`, or discovered signed-in browsers (Chrome, Comet, Brave, Arc, Safari, Edge) via `kageha-browser`. Subagents claim independent tabs with live streaming, per-tab **Take Over**, and automatic LRU idle cleanup. |
| **Native Computer Use** | Controls macOS apps (Accessibility, Screen Recording, Input Monitoring) or Linux X11/Xvfb windows with live streaming and instant user takeover. |
| **Remote Linux VMs (SSH)** | 1-click setup in **Settings → Remote VMs** (**Fetch key** to pin Ed25519 host keys, **Test**, and switch VMs in the thread header) for remote shell, background jobs, remote Chromium browser, and live X11 GUI desktop control. |
| **Interactive Preview & Canvas** | Opens generated HTML apps, SVG charts, Markdown briefs, and rich interactive boards right beside the chat thread. |
| **Image & media generation** | Built-in `generate_image` supporting **Gemini Nano Banana 3.0** (`gemini-nano-banana-3`), OpenAI Image, and Codex Image with automatic provider failover, plus `text_to_speech` and `transcribe_audio`. |
| **Cross-thread continuity** | Maintains bounded global and per-session memory (`Knowledge → Memory`) with background consolidation and automatic context compaction. |
| **Multi-provider routing & failover** | Supports ChatGPT/Codex (multiple named accounts), OpenAI, Anthropic, Gemini, and compatible endpoints with automatic fallback on rate limits or transient outages. |
| **Inline human-in-the-loop** | Structured single-select, multi-select, and quick-option question cards (each with an automatic inline **Other** custom-text option), plus approval gates for sensitive actions. |
| **Integrations, MCP & schedules** | Connects Gmail, Google Calendar/Drive, GitHub, Telegram, Twilio voice, custom MCP servers, reusable skills, and recurring scheduled runs. |

---

## Work from your inbox

Pair a dedicated mailbox in **Settings → Integrations → Gmail** to send Kageha tasks by email and receive finished reports, summaries, and PDFs in the same Gmail thread. Outbound emails to third parties pause for your review before sending. See [docs/GMAIL_INTEGRATION.md](docs/GMAIL_INTEGRATION.md).

---

## Architecture

[![Kageha system architecture diagram](docs/assets/kageha-system-map.svg)](docs/assets/kageha-system-map.svg?raw=1)

[Open full-size diagram](docs/assets/kageha-system-map.svg?raw=1) · [Editable Excalidraw source](docs/assets/kageha-system-map.excalidraw)

Kageha keeps your workspaces, credentials, and run state on the machine that runs it. All browser tabs, shell sandboxes (`sandbox-exec` on macOS, `bwrap` on Linux), secret redaction, and approval receipts are enforced by the Rust host.

---

## Documentation

- [Setup guide](docs/SETUP.md) — downloads, checksums, provider sign-in, and macOS packaging
- [Using Kageha](docs/USAGE.md) — chats, plans, files, approvals, and skills
- [Architecture](docs/ARCHITECTURE.md) — Rust host, runtime loop, storage, and security model
- [Browser architecture](docs/BROWSER.md) — `headless`, `private`, and signed-in browser modes
- [Agents & teams](docs/AGENTS.md) — specialist personas, parallel delegation, and workspaces
- [Linux deployment](docs/LINUX_DEPLOYMENT.md) — `systemd`, `nginx`, HTTPS, SSH hosts, and X11/Xvfb
- [Messaging channels](docs/CHANNELS.md) — Telegram polling and native gateways
- [Plugin connections](docs/PLUGIN_CONNECTIONS.md) — OAuth apps, MCP servers, and extensions
- [Known limitations](docs/KNOWN_LIMITATIONS.md) — current operational boundaries

---

## Get help & security

- Open an issue at [Kageha issues](https://github.com/veerupandey/kageha/issues) with your `RELEASE-INFO`, OS version, and redacted error details.
- Report security issues following [SECURITY.md](SECURITY.md).
- Released under the [MIT License](LICENSE).
