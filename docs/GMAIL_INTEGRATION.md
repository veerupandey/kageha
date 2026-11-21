# Gmail integration

Open **Settings → Integrations → Gmail**. Connect mailboxes for search, message
and thread reading, and attachment access. Each mailbox has its own access
settings. Sending requires a separate Gmail grant and follows Kageha's review
or configured email delivery workflow.

## Configure Google sign-in

1. Create or select a project in https://console.cloud.google.com/ and enable
   the Gmail API.
2. Configure Google Auth Platform branding and audience. During development,
   use Testing and add the Google accounts that will connect as test users.
3. Configure the `https://www.googleapis.com/auth/gmail.readonly` scope.
4. Create an OAuth client of type **Web application**.
5. Register the redirect URI for this Kageha instance. It ends in
   `/api/integrations/gmail/callback`. Use the workspace's public HTTPS address
   for remote access. A local installation can use
   `http://localhost:8788/api/integrations/gmail/callback`.
6. In **Settings → Integrations → Gmail → Google OAuth setup**, enter the Client ID,
   Client Secret, and redirect URI, or import the downloaded Web client JSON.
   Save setup, then click Connect with Google. No restart is required.

The host stores the client secret in the encrypted credential vault. Leave the
secret blank to keep it when the Client ID is unchanged. Changing the Client ID
retires the previous authorization and requires sign-in again. Disconnecting a
mailbox preserves provider setup.

Environment configuration remains available as an alternative:

```dotenv
KAGEHA_OAUTH_GMAIL_CLIENT_ID=your-web-client-id.apps.googleusercontent.com
KAGEHA_OAUTH_GMAIL_CLIENT_SECRET=your-client-secret
KAGEHA_OAUTH_GMAIL_REDIRECT_URI=https://your-kageha-host/api/integrations/gmail/callback
```

The redirect URI must exactly match Google's configuration. Keep the secret
outside version control and frontend environment variables. Restart the backend
after environment configuration. Saved client secrets are never returned to the browser.

## Connect and use

Open Settings → Integrations → Gmail → Connect with Google. Approve access in
the new tab. Return to Settings to see the connection. If the popup is blocked,
use **Open Google sign-in**. Select the mailbox and save access for the agents
you want to use it with. Starting a fresh sign-in replaces the earlier link for
that mailbox. Settings shows the current link when you reopen it. The main agent
has read access to connected mailboxes.

Try “Summarize unread emails in my inbox” or “Find emails from
person@example.com about the contract and read the latest thread.”

The native `integration_read` tool uses `integration: gmail` for operations
including `profile`, `search`, `message`, and `thread`. Select an account by
label or identifier when the request should use a specific mailbox. Gmail links
open in the connected account when you are signed in there.

## Continue a task by email

Reply in the paired Gmail thread to answer a question or revise a result.
Gmail-origin tasks can continue by email without a public workspace address.
For a waiting WebUI question in a workspace without a public address, choose
**Continue in… → Email → Email question**. Kageha sends the question to your
paired Gmail address. Reply in that thread to receive the result there.
To send a private WebUI link, set `KAGEHA_HANDOFF_ORIGIN` to the HTTPS address
of the workspace that owns the task.

Before using a sent message as an approval or reply target, Kageha checks its
message ID, thread, and Sent label in the original mailbox. If a send receipt
is uncertain, Kageha looks up the saved Message-ID in Sent.

For an unverified outbox item, open **Review queued email** in Gmail Settings
and choose **Check Gmail Sent**. Kageha reads the original authorized mailbox
using Gmail’s message ID when available, or the exact submitted Message-ID.
Recent scheduled emails also get automatic Sent checks. Recovery reads Sent and
updates the saved receipt and delivery status.

Paired Gmail handoffs and approval notices save their next Sent check time.
When an older copy is temporarily unavailable, later messages can still be
verified in the same mailbox. The retry times survive a restart.

A reply can arrive while Gmail is still confirming the handoff notice in an
existing conversation. Kageha waits for the notice’s Sent copy and checks that
the reply references that notice’s exact Message-ID before continuing the linked
task. If the original notice remains unverified, Gmail Settings lists the reply
as held.

## Account lifecycle

OAuth uses expiring one-time state, PKCE, offline access, and server-side token
exchange. Tokens are automatically refreshed when needed. A revoked or expired
refresh token requires reconnection. Google may apply shorter refresh-token
lifetimes to apps in Testing; this is not a production verification substitute.

Reconnecting a mailbox that previously had sending permission asks Google for
that permission again. The new grant must include Gmail read and send access
before Kageha restores sending for that mailbox.

The host stores tokens in the encrypted credential vault. Every connector call
checks the current mailbox, grant, and agent access. Use **Add Gmail account**
to connect a different mailbox. Cancelling sign-in invalidates pending
authorization. **Disconnect Gmail** removes local mailbox credentials.
Remove Kageha access in your Google account separately to revoke Google's grant.

The Gmail read-only scope is restricted. Public distribution/production use may
require Google's verification and security assessment depending on usage; this
release does not implement that administrative process or a hosted OAuth service.

References:
- https://developers.google.com/identity/protocols/oauth2/web-server
- https://developers.google.com/workspace/gmail/api/auth/scopes
- https://developers.google.com/workspace/gmail/api/reference/rest/v1/users.messages/list

## Validation

Run `scripts/check_native_integrations.sh` from the repository root. Run the
Settings tests with `npm --prefix frontend test -- src/components/GmailIntegration.test.tsx src/components/IntegrationsSettings.test.tsx`.

Tests mock Google: live account sign-in requires the configured OAuth project and
the mailbox owner's consent.
