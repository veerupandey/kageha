# Kageha

**A lean, self-hosted Rust AI agent workspace built for real autonomous work you can watch, steer, and verify.**

Give Kageha a complex task and watch it work across live parallel browser tabs, terminal commands, native macOS & Linux X11 desktop control with sci-fi HUD overlays, remote SSH hosts, interactive spatial Canvas apps, and live previews — all from one local workspace. Point or drag-to-link directly between any Canvas cards or workspace panels, take over any browser tab or desktop window for sign-ins or 2FA, answer inline questions (with custom text input), hand control back, and keep every file, knowledge base, memory note, and artifact in the thread.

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

### Option 1 — One-line installer (recommended)

Detects your OS and architecture (Apple silicon macOS, including Rosetta 2, or Ubuntu 24.04 Linux x64), downloads and SHA-256 verifies the matching release, installs a `kageha` launcher command, and checks optional capabilities (Chrome/Chromium, `bubblewrap`, Codex CLI):

```sh
curl -fsSL https://raw.githubusercontent.com/veerupandey/kageha/main/install.sh | sh
```

Then start Kageha and connect a model provider in **Settings → Models**:

```sh
kageha open    # Desktop: starts Kageha, opens your browser, and copies the access token
# or on headless Linux:
kageha start   # Run `kageha token` in a second terminal to print the sign-in token
```

Useful installer options:
- `--configure-llm` — optionally configure an LLM provider interactively during install (OpenAI-compatible endpoints like Ollama/vLLM/OpenRouter/LiteLLM, OpenAI, Anthropic, or Gemini)
- `--llm-provider`, `--llm-base-url`, `--llm-model`, `--llm-test` (with `KAGEHA_LLM_API_KEY` env var) — configure an OpenAI- or Anthropic-compatible endpoint headlessly in one command (or pass `--llm-only` to configure an existing install)
- `--version v0.3.1` — install a specific release tag
- `--from-source` — build and install locally (useful on Intel macOS, Linux ARM64, or older glibc distros)
- `--check-only` — inspect OS detection and local readiness without installing
- `--uninstall` — remove installed binaries while keeping your data in `~/.kageha-local`

Example one-shot install with an OpenAI-compatible endpoint (e.g. Ollama or OpenRouter):

```sh
# Local Ollama (no API key needed; model auto-discovered if --llm-model is omitted)
curl -fsSL https://raw.githubusercontent.com/veerupandey/kageha/main/install.sh | sh -s -- \
  --llm-provider ollama --llm-base-url http://127.0.0.1:11434/v1 --llm-model qwen2.5:14b --llm-test

# Hosted OpenAI-compatible gateway
KAGEHA_LLM_API_KEY="sk-..." curl -fsSL https://raw.githubusercontent.com/veerupandey/kageha/main/install.sh | sh -s -- \
  --llm-provider openrouter --llm-base-url https://openrouter.ai/api/v1 --llm-model openai/gpt-4.1
```

### Option 2 — Manual download from GitHub Releases

1. **Download the release** for your platform from [Kageha releases](https://github.com/veerupandey/kageha/releases) (`kageha-macos-arm64.dmg` / `kageha-macos-arm64.tar.gz` for Apple silicon, or `kageha-linux-x64.tar.gz` for Ubuntu 24.04 x64).
2. **Start Kageha:**
   - **macOS `.dmg`:** Drag **Kageha** to **Applications** and open it. Kageha launches the workspace in your browser and copies your local access token.
   - **macOS `.tar.gz`:** Extract the archive and double-click **Start Kageha.command** (or run `./start open` in Terminal).
   - **Linux x64:** Extract the archive and run `./start open` (desktop) or `./start` (headless server), then run `./start token` to print your local sign-in token.
3. **Connect a model provider** in **Settings → Models** (ChatGPT / Codex CLI, OpenAI, Anthropic, Gemini, or any OpenAI/Anthropic-compatible local or hosted endpoint) and send your first prompt.

See [docs/SETUP.md](docs/SETUP.md) for checksum verification, headless setup, and macOS Privacy & Security permissions.

<a id="build-from-source"></a>

### Option 3 — Build from source

Requires stable **Rust** (`cargo`), **Node.js 24** (`npm`), **Git**, and **OpenSSL** (plus Xcode Command Line Tools on macOS for native Computer Use).

```sh
# 1. Build native binaries (include --features computer on macOS; on Linux also build kageha-computer)
cargo build --locked --release -p kageha-loop --features computer --bin kageha --bin kageha-loop
cargo build --locked --release -p kageha-browser --bin kageha-browser
# Linux desktop only (also builds transparent X11 HUD overlay when GTK3 + WebKit2GTK headers are installed):
# cargo build --locked --release -p kageha-computer --bin kageha-computer
# gcc -O2 crates/kageha-computer/native/linux_overlay.c -o target/release/kageha-linux-overlay $(pkg-config --cflags --libs gtk+-3.0 webkit2gtk-4.1 x11)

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
| **Autonomous agent loop & persistence** | Executes multi-step tasks in Rust (`kageha-loop` + `kageha-runtime`) in **Freehand**, **Guided**, or **Lean** harness modes with **Auto / Standard / Persistent** durable checkpoint recovery, shared request budgets, live task plans, and prompt-cache/token accounting. |
| **Whole-UI Spatial Collaboration** | **Point** and one-gesture **Drag-to-Link** across Chat, Canvas cards, Browser, Computer, Preview, and Files with glowing edge-docked S-curve beams, hover tags, clickable chat pills, and **Agent Echo** surface highlights. |
| **Interactive Canvas, Living Apps & Event Reflexes** | Renders interactive boards, charts, and 1 Hz live local data dashboards (`canvas.inspect`, two-way widget state, 1-click error fix) with **Freeform** drag-resize, **Draw-Back** sketching, **Keep as App** pinned zero-LLM refreshes, and **Event Reflexes** (local read-only monitors with duplicate suppression and pinned skills). |
| **Parallel multi-tab browser & Watch-Me-Once Teaching** | Runs `headless`, `private`, or discovered signed-in browsers (Chrome, Comet, Brave, Arc, Safari, Edge) via `kageha-browser`. Subagents claim independent tabs with responsive panel scaling, per-tab **Take Over**, and **Watch-Me-Once** PII-scrubbed demonstration recording into reusable skills. |
| **Native Desktop Control, Quick Bar, HUD & Live Mode** | Controls macOS apps (Accessibility, Screen Recording, Input Monitoring) or Linux X11/Xvfb windows with instant user takeover, OS-wide desktop **Spatial Point**, macOS global **Quick Bar (`⌥Space`)**, opt-in transparent sci-fi HUD annotations, window-pinned AR visors, and **Live** voice + Dual-Brain Canvas captions. |
| **Remote Linux VMs (SSH)** | 1-click setup in **Settings → Remote VMs** (**Fetch key** to pin Ed25519 host keys, **Test**, and switch VMs in the thread header) for remote shell, background jobs, remote Chromium browser, and live X11 GUI desktop control. |
| **Living Knowledge Base & Continuity** | Multi-format document extraction, hybrid BM25 + semantic RRF retrieval, live uncached reads, folder/URL auto-resync (`Knowledge → Knowledge Bases`), bounded global/session memory, and **Cmd+K** unified recall across threads, Canvas, and apps. |
| **Files, Preview & Media Generation** | Inspects images, GIFs, MP4/WebM videos, audio, PDFs, HTML, and source files in **Files**, serves live apps in **Preview**, and includes `generate_image` (Gemini Nano Banana 3.0, OpenAI Image, Codex Image), `text_to_speech`, and `transcribe_audio`. |
| **Multi-provider routing & failover** | Supports ChatGPT/Codex (multiple named accounts), OpenAI, Anthropic, Gemini, Z.ai, LM Studio, and OpenAI/Anthropic-compatible endpoints with provider-diversified automatic fallback and live model switching on **Continue**. |
| **Inline human-in-the-loop & Event Triggers** | Structured single-select, multi-select, and quick-option question cards (with automatic inline **Other** write-in), approval gates for sensitive actions, file/KB event triggers, MCP servers, reusable skills, messaging channels, and recurring schedules. |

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
- [Using Kageha](docs/USAGE.md) — chats, spatial collaboration, Canvas, Knowledge Bases, approvals, and skills
- [Persistent execution](docs/PERSISTENCE.md) — `Auto / Standard / Persistent` budgets, pause/resume, and overnight checkpoint recovery
- [Codex runtime](docs/CODEX_RUNTIME.md) — ChatGPT/Codex CLI sign-in, multi-account setup, and turn reuse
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
