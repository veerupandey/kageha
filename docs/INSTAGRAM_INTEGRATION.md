# Instagram Business integration

Settings → Integrations → Facebook & Instagram provides direct Instagram Login, agent access, and an action review queue. Configure the app in Settings. This integration supports Instagram professional accounts. Business accounts can use Stories publishing where Meta permits it.

## Configure

1. Create a Meta developer app with Instagram API and Instagram Login. Copy the **Instagram App ID and App Secret** into Settings. These are the Instagram product credentials, not a GitHub or Google client.
2. Enter the HTTPS redirect URI and use **Check callback URL** to verify that it reaches this workspace. Register that exact URL in Meta, including its hostname, port, and path.
3. Select the features your app is permitted to request. Reading uses `instagram_business_basic`; publishing, comments, and messaging request their respective `instagram_business_content_publish`, `instagram_business_manage_comments`, and `instagram_business_manage_messages` permissions.
4. Save setup, connect your Business account, and save agent permissions. Read access and permission to prepare actions are separate. Agents cannot execute prepared actions themselves through the integration tools.
5. For notifications, set a random verify token of at least 16 characters. Register the displayed webhook URL and the same token in Meta, configure the relevant fields there, then click **Enable webhooks** for the connected account. Kageha verifies signatures, deduplicates deliveries, and stores receipt metadata.
6. Register the displayed deauthorization and data deletion callbacks. These accept Meta signed requests. Deletion clears the matching connected account and local action history, retaining an anonymous completion receipt for up to 30 days. App configuration remains available for a new connection.

## Agent workflow

`commerce_read` with `app=meta` reads the assigned account’s profile, media, comments, selected media insights, conversations, messages, and publishing quota where granted. Insights availability varies by media type and Meta API version.

`commerce_prepare` with `app=meta` stages posts, comment moderation, or replies using a stable request key. The owner reviews the exact payload in Settings and approves execution. Provide publicly accessible HTTPS URLs for media that Meta needs to fetch. Carousels accept 2–10 images or videos.

Media processing can require another **Check media and publish** click. Saved container IDs prevent duplicate container creation during normal resume. An ambiguous timeout or a server interruption leaves an uncertain/running record and blocks automatic retries. Check Instagram directly before preparing a replacement: this integration cannot prove whether Meta accepted a write whose response was lost.

Messaging is limited to existing conversations and a recent inbound customer message within the standard 24-hour window. No cold outreach or human-agent window extension is implemented.

## Operations and release verification

App secrets, verify tokens, and account credentials live in the native credential vault. The workspace database stores account grants, OAuth attempt records, and action history. Back up the vault and workspace database together. The single-owner deployment protects Settings and agent APIs with workspace authentication. Allow Meta to reach the OAuth, webhook, deauthorization, and deletion paths shown in Settings.

Long-lived tokens refresh on use when fewer than seven days remain. Reconnect if the token expires. Disconnect the existing account before switching to a different App ID. Disconnecting clears that account’s local action records.

Before calling a deployment production-ready:

- Complete Meta review/advanced access and any required business verification for accounts outside the app's development roles. Supply the privacy policy and deletion information required by Meta.
- Confirm the configured Graph API version is supported for your app and selected features.
- Verify OAuth, permission denial, reconnection, webhook challenge/signature, deauthorization, and deletion against the real app.
- Using explicitly approved test content, verify each enabled publish/comment/message operation, processing resume, and permission revocation with the real account.
- Confirm authenticated deployment access, durable encrypted storage, backups, and HTTPS routing.

Local tests mock Meta. Passing them does not establish Meta app approval or successful live publishing. Reference: [Meta's Instagram API with Instagram Login collection](https://www.postman.com/meta/instagram/folder/6raa77c/instagram-api-with-instagram-login).
