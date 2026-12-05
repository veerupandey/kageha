# Kageha

**Kageha is the Rust port of a personal AI agent I built from scratch and have used for a couple of years.** I’m a fan of open source and use models like GLM, DeepSeek, and Qwen. I wanted more control than the agent harnesses I tried gave me, so I built my own.

The original grew into an assistant I use to control my TV, projector, coffee machine, and lights. I keep that repo private because it contains my own home integrations and personal setup.

I’ve ported most of the core features to this public repo, including browser automation, computer use, remote execution over SSH, Linux and Docker workspaces, and specialist agent discovery and delegation. There’s still more to bring over. You can run Kageha on your own machine or server and add your own home integrations through [skills and MCP tools](https://github.com/veerupandey/kageha/blob/main/docs/PLUGIN_CONNECTIONS.md).

[Email Kageha](#work-from-your-inbox) · [Architecture](#architecture) · [Watch the 48-second demo](#demo) · [Kageha Personal on iPhone](#kageha-personal-on-iphone) · [Quick start](#quick-start) · [Features](#features) · [Build from source](#build-from-source)

## Work from your inbox

Send Kageha an email the way you’d ask an assistant. Give it a task, attach the files it needs, and get the finished work back in the same Gmail thread.

> Every day at 8 a.m., find a new AI engineering role and email me a system design study pack with a summary and five PDFs: a company and interview packet, worked solutions, a concepts guide, an architecture atlas, and diagrams.

Kageha saves the schedule, starts the research when each run is due, and replies with a readable summary and the PDFs. Reply in the thread to ask for a deeper explanation, revise a report, or change the schedule.

Pair your Gmail with a dedicated Kageha mailbox in **Settings → Integrations → Gmail**. Kageha verifies requests against your Sent folder. Email addressed to someone else goes to you for review before it is sent. [Set up email commands](https://github.com/veerupandey/kageha/blob/main/integrations/personal/README.md#email-commands)

## Architecture

[![Excalidraw architecture diagram tracing workspace and Personal requests through the Rust agent stack, action backends, and result delivery](docs/assets/kageha-system-map.svg)](docs/assets/kageha-system-map.svg?raw=1)

[Open full-size diagram](docs/assets/kageha-system-map.svg?raw=1) · [Editable Excalidraw source](docs/assets/kageha-system-map.excalidraw)

**Kageha** gives you a workspace for hands-on work. Inspect a live browser, take control to sign in, run commands, steer a turn, and open the files it produces. The browser can use a separate model for bounded decisions while the Rust tools handle actions and receipts. [Rust architecture](https://github.com/veerupandey/kageha/blob/main/docs/ARCHITECTURE.md) · [Browser architecture](https://github.com/veerupandey/kageha/blob/main/docs/BROWSER.md)

**Kageha Personal** runs the same agent stack in a dedicated owner instance. Its gateway keeps requests, replies, reminders, and deliveries tied to the work. You can answer a pending question, follow up on a file, or ask for a saved result from your phone. [Personal architecture](https://github.com/veerupandey/kageha/blob/main/docs/PERSONAL_AGENT_ARCHITECTURE.md)

## Demo

https://github.com/user-attachments/assets/faa3b79a-a9ca-42d3-bc08-60e5146a099e

Kageha turns a support backlog into a brief. On a follow-up, it checks an incident in Chromium and updates the same file. [Download the MP4 from v0.1.0](https://github.com/veerupandey/kageha/releases/download/v0.1.0/kageha-demo.mp4).

## Kageha Personal on iPhone

Use Kageha Personal from iPhone Messages to pick up an earlier conversation, set reminders, and receive files.

<a href="https://github.com/veerupandey/kageha/releases/tag/personal-mobile-preview">
  <img src="docs/assets/kageha-personal-demo.png" alt="Kageha Personal delivers a picnic illustration in iPhone Messages" width="280">
</a>

In this 14-second demo, Kageha returns to a picnic plan after a topic change, delivers a reminder, and sends an illustration in the same iMessage thread.

[Watch the 14-second demo (MP4)](https://github.com/veerupandey/kageha/releases/download/personal-mobile-preview/kageha-personal-demo.mp4) · [Set up Kageha Personal](https://github.com/veerupandey/kageha/blob/main/integrations/personal/README.md)

## Features

| Capability | What you can do |
| --- | --- |
| **Chat and follow-ups** | Attach files, queue a follow-up or steer a running turn, and review tool activity, approvals, and results from the same conversation. |
| **Projects, files, and memory** | Keep chats and artifacts in project workspaces, preview and download results, and use saved knowledge and learned preferences across sessions. |
| **Live browser and research** | Run web research with citations, and watch Kageha navigate, inspect pages, fill forms, and move files in a private Chromium session. Take over from the Browser panel, or explicitly approve a connection to a configured Chrome or Comet session. |
| **Decision models** | Choose a separate model for bounded browser decisions. Kageha supports Clef, Jev, Luna Decisions, and Gemini Decision 1, and can fall back to the regular agent model when a decision route is unavailable or uncertain. |
| **Terminal and computer control** | Run commands in a workspace, attach an SSH-connected Linux machine, start a Docker workstation with a live desktop, or use the optional native macOS desktop helper. |
| **Planning and specialist agents** | Review a plan before execution, run goal-oriented workflows, and delegate work to agents and teams with their own instructions, skills, and tool policies. |
| **Gmail** | Email Kageha a task or recurring request and receive a summary and finished files in the same thread. |
| **Scheduled work and recovery** | Schedule follow-ups and recurring checks. Review persisted job state, action receipts, and recovery progress when interrupted work resumes. |
| **Permissions and connectors** | Review sensitive actions before they run. Connect services such as GitHub, Gmail, and Google Calendar, and add capabilities through MCP, plugins, skills, and hooks. |
| **Models and media** | Bring your own provider credentials or a compatible local endpoint. The catalog includes OpenAI, Anthropic, Gemini, Cloudflare Workers AI, and Command Code. Configure image generation, including Gemini Nano Banana, and speech transcription or synthesis separately. |
| **Personal messaging** | Connect Telegram, or run a separate single-owner instance for WhatsApp and iMessage. Add Twilio for SMS and voice calls, and receive progress, approval requests, and files in supported channels. |
| **Developer interfaces** | Use the terminal UI or connect your own tools through HTTP, MCP, and the Rust, TypeScript, or Python SDKs. |

Optional providers, integrations, messaging channels, and execution targets each require their own setup.

## Quick start

Download the archive and its `.sha256` file from the same [GitHub release](https://github.com/veerupandey/kageha/releases). From the download directory, verify the archive, then extract it. If an archive is unavailable, [build one from source](#build-from-source).

| Platform | Verify the archive | Start and sign in |
| --- | --- | --- |
| **macOS · Apple silicon** | `shasum -a 256 -c kageha-macos-arm64.tar.gz.sha256` | Open **Start Kageha.command**. Once the server is listening, open **Sign in.command** and paste the copied token into the sign-in form. |
| **Linux · x64** | `sha256sum -c kageha-linux-x64.tar.gz.sha256` | Run `./start` and open [127.0.0.1:8788](http://127.0.0.1:8788). Run `./start token` in a second terminal and paste the token into the sign-in form. |

In **Settings → Models**, connect a provider or a compatible local endpoint. Select a model, ask Kageha to create a short checklist, and open the result in **Files**.

Install Chrome or Chromium on the host to run browser tasks. See [browser setup](docs/BROWSER.md) for profile choices.

The launcher stores chats and settings in `~/.kageha-local`. Use an absolute `KAGEHA_DATA_DIR` for a separate instance and `KAGEHA_WEBUI_PORT` to change the port. Use the same settings when retrieving the sign-in token. Press **Ctrl-C** to stop the launcher.

## Build from source

Install stable Rust with Cargo, Node.js 24 with npm, Git, and OpenSSL. From a checkout of this repository, run `scripts/package_release.sh`, extract the archive in `dist/`, and follow the [quick start](#quick-start).

For a development checkout, build and run the web app directly.

```sh
cargo build --locked --release -p kageha-loop
npm --prefix frontend ci
npm --prefix frontend run build
scripts/start_webui.sh start
```

The development server listens on [127.0.0.1:8788](http://127.0.0.1:8788) by default and writes its sign-in token to `.kageha/rust-webui/server.token`. Run `scripts/start_webui.sh stop` to stop it.

## Guides

- [Using Kageha](https://github.com/veerupandey/kageha/blob/main/docs/USAGE.md) covers chats, files, planning, and approvals.
- [Linux deployment](docs/LINUX_DEPLOYMENT.md) covers service setup, HTTPS, SSH, and Docker.
- [Browser setup](https://github.com/veerupandey/kageha/blob/main/docs/BROWSER.md) and [browser decisions](https://github.com/veerupandey/kageha/blob/main/crates/kageha-browser-decisions/README.md) cover browsing modes and typed model configuration.
- [Personal companion](https://github.com/veerupandey/kageha/blob/main/integrations/personal/README.md) covers WhatsApp, iMessage, SMS, and voice setup.
- [Agents and teams](https://github.com/veerupandey/kageha/blob/main/docs/AGENTS.md), [Rust architecture](https://github.com/veerupandey/kageha/blob/main/docs/ARCHITECTURE.md), and [SDKs](https://github.com/veerupandey/kageha/blob/main/sdk/README.md) cover configuration and integration.

Released under the [MIT License](LICENSE).
