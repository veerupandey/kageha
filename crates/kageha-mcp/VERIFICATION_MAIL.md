# Protected verification mailbox adapters

The protected browser verification path supports a configured MCP mailbox adapter
in addition to Gmail. Configure an enabled server through `POST /api/mcp` with
`read_only_tools` containing the adapter's tool name and `verification_mail_tool`
set to the same name. This is an operator trust decision: configure only an adapter
whose read is safe to repeat and which correctly verifies message authentication.
An MCP tool's own annotations are not sufficient. The agent also needs access to
the MCP tool and browser input under its existing policies.

The selected tool receives `{sender, recipient, after_ms}` and must return MCP
`structuredContent` containing `{complete: true, messages: [...]}`. Each message
is `{sender, recipient, received_ms, authentication: {dmarc: "pass", aligned_domain},
text}`. Times are Unix milliseconds. The adapter must return all matching recent
messages (at most ten), indicate incomplete results with `complete: false`, and
must only claim DMARC alignment from trusted provider authentication results.
`text` is bounded plain text, not HTML. Errors or ambiguous responses fail closed.

The host checks the address, authentication, freshness, unique code and site binding
again. Codes and message bodies pass only through the private in-memory MCP read;
they are not stored in MCP receipts or returned to the model. The adapter itself
and its mail provider remain responsible for their own logging and storage. For a
sender outside the site's domain, the exact sender must appear in visible text of
the currently observed main-frame HTTPS page. A site can still echo a code in other
content, and a general-purpose mailbox tool is not a protected adapter.

## Microsoft Graph adapter

`integrations/outlook-verification/adapter.mjs` implements the contract for a
Microsoft Graph mailbox. It requires Node 18+ and an operator-provisioned delegated
Graph access token with permission to read message bodies and headers (such as
`Mail.Read`). Configure a stdio MCP server with the Node executable as `command`,
the absolute adapter path in `args`, and set `KAGEHA_GRAPH_ACCESS_TOKEN` in its MCP
environment. Set both `read_only_tools: ["verification_mail"]` and
`verification_mail_tool: "verification_mail"`. The MCP settings store its
environment as a managed secret; do not put the token in a chat or command line.
Also set `KAGEHA_GRAPH_TRUSTED_AUTHSERV_ID` to the exact verifier identity in
your tenant's `Authentication-Results` headers. The adapter fails closed when it
is missing or mismatched.

This is an opt-in adapter and is not an automatic connection to an existing Outlook
integration. Tokens expire and must be refreshed through the operator's identity
workflow. The adapter calls only `https://graph.microsoft.com/v1.0`, disables
redirects, requests text bodies, and refuses multiple or failed authentication
headers and incomplete result pages. It relies on Exchange Online stamping the
single Authentication-Results header with that identity; deployments must strip
untrusted Authentication-Results headers at the mail boundary, since an attacker
can copy the same identity into a forged header. Microsoft documents
[Graph message access](https://learn.microsoft.com/en-us/graph/api/user-list-messages?view=graph-rest-1.0)
and [Exchange authentication headers](https://learn.microsoft.com/en-us/microsoft-365/security/office-365-security/message-headers-eop-mdo).
