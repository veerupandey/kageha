# Set up Kageha

Get to a first reply with one chat provider. You can add images, browsing, and connected apps later.

## 1. Download and start Kageha

### Automatic install script (macOS & Linux)

Run the installer to detect your OS and architecture, verify the download's SHA-256 checksum, install the `kageha` launcher (and `Kageha.app` on macOS when a `.dmg` is available), and check optional system prerequisites:

```sh
curl -fsSL https://raw.githubusercontent.com/veerupandey/kageha/main/install.sh | sh
```

Start Kageha with `kageha open` (or `kageha start` on headless Linux, then `kageha token` in a second terminal). Pass `--configure-llm` for an optional interactive LLM setup wizard during install, `--llm-provider` / `--llm-base-url` / `--llm-model` (with `KAGEHA_LLM_API_KEY`) to configure an OpenAI- or Anthropic-compatible endpoint headlessly (or `--llm-only` on an existing install), `--from-source` to build locally on Intel Macs, Linux ARM64, or older glibc distributions, `--version TAG` to pin a release, or `--uninstall` to remove the binaries while preserving `~/.kageha-local`.

### Manual download

Pick the download for your computer. The release notes describe the signing status and verification for that version. [Kageha releases](https://github.com/veerupandey/kageha/releases)

| Computer | Download |
| --- | --- |
| Mac with an Apple M-series chip | `kageha-macos-arm64.dmg` when listed in the release, or the `kageha-macos-arm64.tar.gz` preview archive |
| Ubuntu 24.04 on a 64-bit Intel or AMD PC | `kageha-linux-x64.tar.gz` |

On a Mac, see **Apple menu → About This Mac** for your chip. On Linux, `uname -m` prints `x86_64` for the x64 build. Use a current browser to open the workspace. The downloads include Kageha’s services and web interface. Other Linux distributions need a compatible glibc version. Ubuntu 24.04 builds can require glibc 2.39.

To verify the download, put its matching `.sha256` file in the same folder. From that folder, run just the line for the file you downloaded. Open the disk image or extract the archive once the command reports `OK`.

```sh
# macOS disk image
shasum -a 256 -c kageha-macos-arm64.dmg.sha256

# macOS preview archive
shasum -a 256 -c kageha-macos-arm64.tar.gz.sha256

# Linux x64
sha256sum -c kageha-linux-x64.tar.gz.sha256
```

- **macOS disk image.** Open the image, drag **Kageha** to **Applications**, then open it from **Applications**. Kageha opens your browser and copies the access token. Select **Kageha → Copy Access Token** if you need to copy it again.
- **macOS preview archive.** Open the extracted folder and double-click **Start Kageha.command**. Paste the copied token when your browser prompts you. If macOS shows a security alert, check the release notes and Apple’s guidance. [Opening downloaded software on macOS](https://support.apple.com/en-us/102445)
- **Linux desktop or macOS Terminal.** Run `./start open` in the extracted folder and keep that terminal running. If your browser opens without a copied access token, run `./start token` from the same folder in a second terminal and paste the token into Kageha. You can also open the address printed by the launcher.
- **Headless Linux.** Run `./start` in the extracted folder. Open [http://127.0.0.1:8788](http://127.0.0.1:8788) on the host, or forward that port over SSH to reach it from your computer. Run `./start token` in a second terminal from the same folder and paste the token into the browser. [Linux deployment](LINUX_DEPLOYMENT.md)

Earlier archives use `./start` and `./start token` for manual sign-in. On macOS, those versions also include a separate **Sign in.command** shortcut.

Choose **Quit Kageha** in the Mac app to stop its services. For archives, keep the launcher terminal open while you use Kageha and press **Ctrl+C** there to stop it. Start Kageha again to return to your chats.

## 2. Connect one chat provider

Select **Connect a provider** in a new chat or open **Settings → Models**. Pick the option that matches what you already have.

| What you have | What to enter or do |
| --- | --- |
| **ChatGPT with Codex access** | Install the official Codex CLI on the computer running Kageha. In **ChatGPT / Codex**, select **Sign in with ChatGPT**, then **Continue in browser**. If the CLI is already signed in, Kageha can use that session. [Install Codex](https://learn.chatgpt.com/docs/codex/cli) |
| **OpenAI API key** | In **OpenAI API**, paste your project key and select **Save**. API usage follows your OpenAI project’s billing and limits. [OpenAI API keys](https://platform.openai.com/api-keys) |
| **Anthropic API key** | In **Anthropic API**, paste your Claude Platform key and select **Save**. [Claude API setup](https://platform.claude.com/docs/en/api/overview) |
| **Gemini API key** | In **Gemini**, paste your Google AI Studio key and select **Save** (supports Gemini chat models as well as image generation). [Get a Gemini API key](https://aistudio.google.com/apikey) |
| **Another hosted provider or a local model (LM Studio, Ollama, Z.ai, etc.)** | Expand **Add a compatible API endpoint**. Enter a provider name, choose the API format, and fill in the base URL and API key if required. Use **Find models** or **Enter a model ID manually**, then select **Connect**. |

For **OpenAI-compatible** providers, use the base URL from the provider’s docs, commonly ending in `/v1`. For **Anthropic-compatible** providers, use their Messages API base URL. The chat model should support tool calls if you want Kageha to work with files and other tools.

For a key that can run a model but cannot list models, open **Add a compatible API endpoint** and enter the provider's exact model ID manually. Choose the API format the key can use.

| API format | Base URL for the official provider |
| --- | --- |
| OpenAI-compatible (Chat Completions) | `https://api.openai.com/v1` |
| OpenAI Responses | `https://api.openai.com/v1` |
| Anthropic-compatible (Messages) | `https://api.anthropic.com` |

For a remote host or to finish Codex sign-in in Terminal, run `codex login` and `codex login status` on the machine running Kageha. On a headless host, Codex supports `codex login --device-auth` when device sign-in is enabled in your ChatGPT account or workspace. Return to Kageha and select **Check Codex connection**. [Codex connection details](CODEX_RUNTIME.md)

### Add another Command Code key or Codex sign-in

In **Settings → Models → Provider connections**, select **Add connection** and choose Command Code or ChatGPT / Codex. Add an optional label such as **Work** or **Personal**. Paste the Command Code API key, or save the Codex connection and sign in from its card.

In the composer, choose the model listed with the connection label. To verify all configured providers and connections at once, use **Test providers** in **Settings → Models**. Automatic fallback diversifies across distinct providers and named accounts rather than retrying only the same exhausted key. To use a specific connection for a scheduled job, tell Kageha which model and connection to use when you create or update the schedule. Kageha saves the selection with the chat or schedule so it can use the same connection after a restart.

## 3. Send your first message

Select **Start chatting** in setup or open a new chat if your model is already connected. To try a short provider request from setup first, select **Test connection**. Then send the prompt below.

> Reply with one sentence saying Kageha is ready.

Once you see a reply, try a task that leaves you a file you can inspect.

> Save a three-item day-trip packing checklist as `first-run.md` in this chat’s workspace.

Open **Files** to see the Markdown file. The checklist uses the chat model and workspace tools.

## Optional: generate images with Gemini

In **Settings → Models → Gemini images**, paste your Gemini API key and select **Connect images**. Use a Google AI Studio project with access to Gemini image generation. Your chat model can stay selected. [Get a Gemini API key](https://aistudio.google.com/apikey)

Try this prompt in chat.

> Use Gemini to generate a watercolor illustration of a red canoe on a quiet lake. Save it to this chat’s files.

Image requests use your Google project’s quota and billing. Check AI Studio if the key saves successfully but generation is declined. [Gemini API keys](https://aistudio.google.com/docs/api-key)

## If you get stuck

| What you see | What to check |
| --- | --- |
| The browser says it cannot connect | Keep Kageha running. In the Mac app, choose **Kageha → Open Workspace**. For an archive use the address printed by the launcher. If port 8788 is in use, quit the older instance or start the archive with `KAGEHA_WEBUI_PORT=8789 ./start open`. |
| The sign-in form rejects the token | Choose **Kageha → Copy Access Token** in the Mac app or run `./start token` from the installation you started. Paste the token into the local Kageha sign-in form. |
| Codex is missing or signed out | Run `codex --version` and `codex login status` on the Kageha host under the same user. After an install or login, refresh the connection or restart Kageha from the terminal that finds `codex`. |
| Saved credentials are locked | Select **Unlock saved credentials** in **Settings → Models** and respond to the macOS Keychain prompt. |
| The provider rejects chat requests | Check the key, model access, and billing or quota in the provider’s dashboard. For compatible servers, check the protocol, base URL, and exact model ID. |
| The model replies but cannot create a file | Switch to a model with tool calling and try again in a new chat. |

The launcher keeps chats and settings in `~/.kageha-local`. Set an absolute `KAGEHA_DATA_DIR` for a separate instance and use the same directory when retrieving that instance’s token.

To update, quit the old app or stop its launcher. Replace the Mac app in **Applications**, or extract a new archive into a separate folder. Use the same data directory to keep your chats. Check the release notes for version-specific migration steps.

Run `./start doctor` from the extracted folder to check that the required binaries, web interface, and model catalog are in place.

For help, share the contents of `RELEASE-INFO`, your operating system, the setup step, and the error message with credentials removed. Find `RELEASE-INFO` at the top of the extracted folder. On Mac, Control-click **Kageha** in Finder and choose **Show Package Contents**, then open `Contents/Resources/RELEASE-INFO`. For earlier packages, share the download’s release tag. [Kageha issues](https://github.com/veerupandey/kageha/issues)

## Build from a checkout

Use stable Rust with Cargo, Node.js 24 with npm, Git, and OpenSSL. Run `scripts/package_release.sh` from the repository root to build an archive. To run the Rust WebUI directly from a development checkout, use the build and launcher commands in the README. [Build from source](../README.md#build-from-source)

### Package the Mac disk image

For a public disk image, check out the release tag on the signing Mac. Put the Apple silicon archive, its checksum, and the same run’s `browser-qualification` receipt in the ignored `dist` directory. Save the receipt as `dist/browser-qualification.json`. Set `KAGEHA_MACOS_SIGN_IDENTITY` to your Developer ID Application certificate fingerprint and `KAGEHA_MACOS_NOTARY_PROFILE` to your stored `notarytool` Keychain profile. Replace the version below with the release version. [Apple notarization guidance](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution/)

```sh
scripts/package_macos_app.sh \
  --archive dist/kageha-macos-arm64.tar.gz \
  --output dist/macos-distribution \
  --version 0.2.1 \
  --notarize \
  --qualified-sha256 "$(node -p 'require("./dist/browser-qualification.json").archiveSha256')"
```

The script tests the app copied from the stapled image before writing the image and checksum for the release. For local testing, use `--ad-hoc` and a new output directory to produce an image labeled `local-test`.

## Connect capabilities

- Configure models in **Settings → Models**. The launcher reads the shipped model catalog. For source checkouts, the maintained catalog is `resources/models.yaml`.
- Use **Settings → Channels** to configure Telegram or a supported native channel gateway. [Channels](CHANNELS.md)
- Use **Settings** to review configured integrations, skills, plugins, and MCP servers. The agent can use `discover_capabilities` to find tools and connections allowed in the current chat. [Capability discovery](CAPABILITY_DISCOVERY.md)
- Install Chrome or Chromium on the Kageha host to use the managed Browser panel. Configure a Chrome or Comet endpoint (or enable `chrome://inspect/#remote-debugging`) to attach a signed-in profile. [Managed browser setup](BROWSER.md#three-browser-modes)
- On macOS, grant Accessibility, Screen Recording, and Input Monitoring permissions in **System Settings → Privacy & Security** when prompted to enable native desktop control.
- Import old chats, profiles, and project data through the release’s migration command. [Migration](MIGRATION.md)
