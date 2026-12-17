# Use your ChatGPT account with Codex

Kageha uses the official Codex CLI on the host running Kageha. Install the CLI and choose **ChatGPT / Codex** in Kageha’s model setup. Kageha can reuse an existing Codex CLI sign-in. [Install Codex](https://learn.chatgpt.com/docs/codex/cli) · [Kageha setup](SETUP.md#2-connect-one-chat-provider)

If you prefer to sign in from a terminal, use the same OS account that starts Kageha.

```sh
codex login
codex login status
```

Return to Kageha and select **Check Codex connection**. The composer shows the models available through your signed-in Codex account. To use a key from an OpenAI API project, choose **OpenAI API** in model setup.

## Remote hosts

Run `codex login --device-auth` on the Kageha host, follow the official sign-in link, then refresh the connection in Kageha. Device sign-in requires the relevant setting to be enabled in your ChatGPT account or workspace. [Codex authentication](https://learn.chatgpt.com/docs/auth#login-on-headless-devices)

## Multiple Codex accounts

Add additional ChatGPT / Codex workspaces in **Settings → Models → Provider connections** (**Add connection → ChatGPT / Codex**). Each named connection keeps its own isolated Codex home directory and login state, appears with its label in the composer, and can act as an independent fallback route when another workspace runs out of quota.

## How it works

The Codex CLI owns the ChatGPT session and credentials. Kageha uses `account/read` and `model/list` through the local Codex app server to determine which models to offer. Set `KAGEHA_CODEX_BIN` to an absolute path when the CLI is installed outside the usual locations.

For a turn, Kageha passes the conversation and enabled tool schemas to Codex, reuses the active Codex turn across matching tool batches to preserve prompt-cache prefixes, and records cached/fresh input token coverage (including delayed usage reports). Kageha runs proposed tool calls through its normal approval, execution, and recording paths. Image generation through a configured Gemini API key follows the same Kageha tool path. [Gemini image setup](SETUP.md#optional-generate-images-with-gemini)

Set `KAGEHA_DISABLE_LOCAL_CODEX=1` for a deployment where the local Codex connection should be disabled.
