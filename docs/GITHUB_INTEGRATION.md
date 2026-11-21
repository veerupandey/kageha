# GitHub integration

Open **Settings → Integrations → GitHub** to connect one or more GitHub
accounts. Each account has its own repository selection and agent access.

## Connect with a fine-grained token

1. On GitHub, create a fine-grained personal access token. Select the resource
   owner and repositories you want to expose. Grant **Contents**, **Issues**, and
   **Pull requests** read access (metadata access is included by GitHub).
2. Paste the token into the GitHub card and select **Connect token**. Open
   **Connect another way** if the card offers GitHub sign-in first.
3. Select repositories and agents, then **Save access**. No agents have access
   until explicitly assigned. Each selected agent can read every selected repository.
4. Ask an assigned agent: “List my GitHub repositories”, then “Read the README
   in owner/repository” or “Summarize pull request 12 and its changed files”.

Use **Check connection** to verify the account and reload repositories.
GitHub applies the token's permissions to each repository operation. Use
**Reconnect** to replace an expired token and **Add GitHub account** for a
different login.

## Browser authorization with a GitHub App

Register a GitHub App with read access to Contents, Issues, and Pull requests.
Enable **Device flow** in its settings, install it on the selected repositories,
and set `KAGEHA_OAUTH_GITHUB_CLIENT_ID` in the Kageha server environment.
Restart the backend to expose **Connect with GitHub**. Follow the displayed link,
enter the one-time code, and approve authorization. Then select repositories
and agents. Reopening Settings restores an unexpired sign-in for that account.

For expiring GitHub App user tokens, configure
`KAGEHA_OAUTH_GITHUB_CLIENT_SECRET` on the same server to enable refresh.
Keep the client secret in the server environment.

[GitHub App authorization and device flow](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/generating-a-user-access-token-for-a-github-app)

## Storage and access

The host stores each account's credentials in its encrypted credential vault.
The Settings form receives the public device verification code while the code
used by the host for token exchange stays in the vault. Every connector call
checks the current account, agent, and repository grants. **Disconnect** removes
local credentials. To revoke authorization at GitHub, remove the token or app
from your GitHub settings.

## Agent tools

The native `integration_read` tool uses `integration: github`. Use the
`status` operation to list the accounts and repositories assigned to the agent.
Read repository content, issues, and pull requests through a `repos/OWNER/REPO/…`
path and select an account by its label or identifier when needed. GitHub's
API limits apply to files, listings, and diffs.

## Verification

Run `scripts/check_native_integrations.sh` from the repository root. The native
fixture covers device authorization, pending sign-in recovery after a host
restart, account isolation, scoped repository access, and disconnect. Run the
Settings test with `npm --prefix frontend test -- src/components/IntegrationsSettings.test.tsx`.
A live private-repository check requires the account owner's authorization.
