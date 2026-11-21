# Plugin setup and account connections

Kageha imports supported OpenAI and Anthropic package contributions. Review the
package preview for available components and unsupported features. The Installed
view shows package status, and Connections shows MCP configuration and status.

## Native extension settings

Open **Settings → Extensions → Installed → Configure** to edit a connection with
its own settings page. **Connections** also offers advanced MCP setup.

For an installed native plugin, declare a `userConfig` object in
`.codex-plugin/plugin.json`. For example:

```json
{
  "name": "example",
  "mcpServers": "./.mcp.json",
  "userConfig": {
    "account": { "type": "string", "title": "Account", "required": true },
    "api_token": { "type": "string", "title": "API token", "sensitive": true, "required": true },
    "include_archived": { "type": "boolean", "title": "Include archived items", "default": false },
    "region": { "type": "string", "title": "Region", "options": ["US", "EU"], "default": "US" }
  }
}
```

Bind each field to an environment variable in the owning stdio server's
`.mcp.json` entry, such as `"EXAMPLE_TOKEN": "${user_config.api_token}"` in its
`env` object. References occupy the whole value. Kageha sends the values only
to that server and masks saved secret fields in the form. Install a package
version with these declarations to expose its settings.

Zoho Mail uses a built-in settings page for its existing connection. Connect
through a Zoho Self Client authorization code or an existing refresh token.
**Test mailbox** checks read access before you select a default mailbox.
**Save and verify Zoho mailbox** checks read access before enabling the
account or replacing its credentials. Opening a disabled account's settings
only loads the saved configuration. Use **Test mailbox** to check it explicitly.
Settings retains the last check for the saved account. If verification fails,
Personal waits for a successful check before resuming mailbox work. Use
**Test saved mailbox** in Personal Desk after restoring access.
If Settings shows **Connector not installed** or **Connector files missing**,
ask your workspace administrator to register or restore the connector. Choose
**Check again** to reload the setup once the connector is available.

## User flow

1. Open **Settings → Extensions → Installed**. Review the package preview and install the components you approve.
2. Open **Connections**. Use **Configure** for declared settings, **Enable** for a configured server, or **Connect** for a supported remote OAuth server.
3. Complete provider consent in your browser. Kageha initializes the server and lists its tools when enabling the connection. **Test** checks the connection from the host. Enter secrets through Settings or the provider's own sign-in page.

If a grant expires, use **Reconnect** on the affected server. An existing
connection can be disabled or removed from Connections. Removing a standalone
connection retires its saved credentials. Provider-side revocation is available
in the provider's account settings.

Connections shows when authorization is still pending. If you finish consent
while Settings is closed, return to Connections and choose **Enable** for the
authorized server, or **Verify** when reconnecting an enabled server.

For a standalone streamable HTTP server that requires OAuth, select
**This server requires OAuth**, save it, then choose **Connect** on its card.
This saves the server before starting provider discovery and authorization.

**Import JSON** accepts an `mcpServers` object. It saves local stdio and
streamable HTTP entries as disabled connections. Existing names are preserved
and checked before any entry is added. Local entries support `command`, `args`,
and `env`. HTTP entries support `url`, `headers`, and an optional `oauth`
declaration. Use **Enable** to start a local server or verify an HTTP server
with saved headers. Use **Connect** for OAuth consent.

## Supported setup paths

- Local stdio servers can use declared typed settings and package-relative execution. Commands run on the Kageha host.
- Remote MCP servers can use configured headers or, where supported, Kageha's native OAuth flow. Kageha supports protected-resource and issuer discovery, PKCE, existing client registrations, and supported dynamic registration and metadata documents.
- Official app mappings can use eligible native accounts after you authorize them under **Integrations**. Use the package's app mapping controls to associate other supported app identities with an existing MCP server. [Capability discovery](CAPABILITY_DISCOVERY.md)

## Deployment prerequisites

Register the loopback callback configured for the MCP client with the provider.
The default `http://127.0.0.1:12799/callback` expects the authorization browser to
reach the Kageha host's loopback listener. Configure trusted public HTTPS
resource and issuer origins through `KAGEHA_MCP_OAUTH_TRUSTED_ORIGINS` where
required. `KAGEHA_MCP_OAUTH_CLIENT_METADATA_URL` can supply a validated HTTPS
client metadata document for servers that support it. [OAuth configuration](CAPABILITY_DISCOVERY.md)

Persist the workspace state and its credential-vault key across restarts. The
native backend uses macOS Keychain when applicable or an operator-provided key.
Older workspaces with plaintext or split OAuth credentials use the offline
`kageha-loop migrate-credentials STATE_DIR` command. Stop the workspace first
and use its existing credential vault and key configuration. Modern workspaces
start normally.
Configure Google Calendar accounts separately in **Settings → Integrations**.

## Design constraints and research provenance

The October 3, 2026 connection research informed these constraints. These are
requirements for extending support, not a claim that every imported package or
provider flow is verified. Historical inventory counts and Python importer gaps
are superseded by the native setup paths above.

- Preserve declared setup fields, sensitive values, dependencies, transport/cwd and
  source revision when normalizing manifests. An imported package or marketplace
  listing alone does not establish compatibility. Host app mappings do not supply
  portable credentials. [OpenAI packaging](https://developers.openai.com/plugins/build/plugins),
  [Claude manifest reference](https://code.claude.com/docs/en/plugins-reference).
- Keep installation, activation, account authorization and feature verification
  distinct. A missing connection should not disable unrelated components. Bind an
  account explicitly to its operator/backend, issuer, resource, client and scopes;
  package names alone cannot authorize sharing credentials.
- Use protocol discovery and supported registration mechanisms; do not copy a
  foreign host's client identity. Provider prerequisites can require administrator
  registration. The research identified Calendar preview eligibility and Slack/
  GitHub registration restrictions; recheck them before claiming support.
  [MCP authorization](https://modelcontextprotocol.io/specification/2025-11-25/basic/authorization),
  [Calendar setup](https://developers.google.com/workspace/calendar/api/guides/configure-mcp-server),
  [Slack MCP](https://docs.slack.dev/ai/slack-mcp-server/),
  [GitHub host guidance](https://github.com/github/github-mcp-server/blob/main/docs/host-integration.md).
- Browser secure login and MCP OAuth are separate grants. URL elicitation may link
  a downstream account; opening its URL does not prove completion. Collect secrets
  only through secure settings/provider flows. [MCP elicitation](https://modelcontextprotocol.io/specification/2025-11-25/client/elicitation).
- Check current authorization at invocation even when a run pins a plugin revision.
  Disconnect must prevent new calls and stale refresh/setup from restoring access.
  Preserve uncertain write receipts; authentication recovery cannot justify replay.
- Verify setup, refresh, disconnect, restart and feature access in each supported
  deployment. Record source/runtime revision, tested features and granted scopes
  without secrets. Mock consent does not certify a real provider integration.

A hosted linking service was a possible future option, not a prerequisite. Keep
connection ownership at the backend and persist its state/key rather than copying
provider tokens to every worker. See [Known limitations](KNOWN_LIMITATIONS.md).

## Verification

Run `cargo test --locked -p kageha-loop --lib ui_mcp` for the native connection
and OAuth tests. Run `npm --prefix frontend test -- src/components/McpSettings.test.tsx src/components/ExtensionsPanel.test.tsx src/components/Sidebar/PluginsPanel.test.tsx`
for the Settings views. A live account check uses a provider registration and
authorized sign-in.
