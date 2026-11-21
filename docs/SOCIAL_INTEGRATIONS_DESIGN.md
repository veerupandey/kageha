# Social accounts: design and release checklist

## Decision

Use two official connection routes under one collapsible **Facebook & Instagram** card. Facebook Login for Business discovers managed Pages and their linked Instagram professional accounts. Direct Instagram Login supports Business and Creator accounts without requiring a linked Page. The owner selects discovered Facebook assets before their tokens enter the connected-account store; no agents are assigned automatically.

Personal Instagram and Facebook profiles are a separate manual-content workflow: prepare content in a thread, copy the caption into Settings, and download it for manual publication. They are never presented as connected publishing destinations. No scraping-based login or personal-profile posting is implemented.

Meta's [official Instagram collection](https://www.postman.com/meta/instagram/documentation/6yqw8pt/instagram-api) supplies the Page-token discovery and Instagram publishing sequence used here. Its [Facebook Login overview](https://www.postman.com/meta/instagram/folder/u4g5a2a/instagram-api-with-facebook-login) describes the linked-Page and professional-account requirements. The developer documentation endpoints returned HTTP 429 during research; live behavior must therefore still be verified on the deployment's own app. Hyperagent's observed OAuth URL shows a configured Facebook business login flow, but does not establish its permission approval or backend architecture.

## Boundaries and storage

`Settings → Integrations → Facebook & Instagram` stores independently keyed connections for direct Instagram accounts, Facebook Pages, and Instagram accounts reached through Facebook. App secrets, webhook verify tokens, and account tokens live in the native credential vault. Grants, review history, and webhook receipt metadata live in the workspace database. Reconnection keeps grants and review history for the same account. Disconnect accounts before switching their provider App ID.

An agent calls `commerce_read` with `app=meta` and `operation=list` to list its assigned social accounts. Subsequent `commerce_read` and `commerce_prepare` calls use the returned account key. Each call checks the account's grants and capabilities. Approval checks those grants again and records dispatch before sending the action. Linked Instagram accounts use their Facebook Page credential. Direct Instagram accounts use their direct Instagram credential.

The workspace has a single owner and runs one backend worker. Mount the owner Settings APIs behind workspace authentication. Provider callbacks use OAuth state, webhook signatures, or deletion receipt codes.

## Implemented capabilities

| Connection | Reads | Reviewed writes |
| --- | --- | --- |
| Direct Instagram | Profile, media, comments, selected media insights, conversations/messages, publishing limits | Images, Reels, Stories where supported, carousels, comment replies/moderation, customer replies within the standard window |
| Instagram through Facebook | Profile, media, comments, media insights with the corresponding grant, publishing limits | Media publishing and comment replies/moderation |
| Facebook Page | Profile, published posts, direct post comments with user-content permission | Text, link, single-image posts; replies to direct post comments |

Facebook Messenger, Instagram messaging through Facebook, Page videos/Reels, Page analytics, and scheduling are not advertised as implemented. Availability also depends on actual granted scopes, Page tasks, media type, account type, and Meta's API behavior. The UI shows current capabilities rather than assuming every discovered asset supports every action. Direct and Facebook-route identifiers can refer to the same real account; users should choose one publishing route per account to avoid cross-route duplicate preparation.

## Setup and failure handling

Configure a company-owned Meta app once for hosted use, or let the self-hosting owner supply credentials in Settings. For Facebook use a **Facebook Login for Business configuration that returns a user access token**. Discovery uses `/me/accounts`. System-user and business-portfolio onboarding require a different discovery flow. In Settings, use **Check callback URL** to verify that the entered HTTPS callback reaches the current workspace from this browser. Register the exact redirect, webhook, deauthorization, and deletion URLs in Meta.

Start with `pages_show_list`, `pages_read_engagement`, and `instagram_basic` as needed. Add only the permissions for enabled operations: `pages_manage_posts`, `pages_manage_engagement`, `pages_read_user_content`, `pages_manage_metadata`, `instagram_content_publish`, `instagram_manage_comments`, and `instagram_manage_insights`. Direct Instagram credentials and scopes remain separate. Public access requires Meta review/advanced access and any required verification.

OAuth state and candidate selection expire after ten minutes. Unselected candidate tokens are removed on selection/cancel or expiry when status is read. Reauthorization marks accounts owned by that Facebook identity stale until explicitly selected again. Transport failures on writes produce uncertain records and are never automatically replayed. A process interruption after a running marker likewise requires checking the provider directly.

Direct tokens renew on use near expiry. Facebook Page connections conservatively require reconnection when the originating long-lived authorization expires. Signed webhooks record bounded receipt metadata, without running an agent. Signed deauthorization/deletion callbacks clear the matching local connection records; deletion receipt retention is bounded.

### Importing saved accounts

Stop the workspace backend and back up its state, native credential vault, and encrypted integration directory. Use the workspace’s credential vault configuration when running the migration. Pass the previous `integrations` directory followed by the native workspace state directory.

```sh
kageha-loop migrate-integrations social /path/to/previous/integrations /path/to/native/state
```

The command reads the source snapshot and imports saved app setup, account scopes, agent grants, review history, and valid deletion receipts. A workspace checkpoint prevents a subsequent run from recreating disconnected accounts. An interrupted review enters the uncertain state. Start any in-progress sign-in again.

If the previous app used Graph Explorer or another callback outside Kageha, existing saved accounts remain available. Register Kageha’s public HTTPS callback with Meta and save it in Settings before starting a new sign-in through that app. The saved App Secret is available for that setup. Start the backend and validate provider status and the saved account list in **Settings → Integrations → Facebook & Instagram**. Keep the encrypted source in the rollback backup.

## Live release gates

- Resolve developer-portal access and configure the deployment's own app; other services' client IDs cannot be reused.
- Verify both OAuth routes, selective permissions, multiple accounts, state replay rejection, callbacks, reconnect, and local/provider revocation.
- Obtain explicit approved sample content before testing live publishing, moderation, or replies.
- Verify Page post/comment fields and all enabled Instagram operations against the selected API version.
- Verify authenticated deployment access, encryption-key backup, single-worker operation, and provider review requirements.

Mock tests and a successful frontend build validate code paths, not Meta app approval or live production connectivity.
