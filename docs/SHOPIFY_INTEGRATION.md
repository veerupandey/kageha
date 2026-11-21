# Shopify integration

Settings → Integrations → Shopify supports multiple stores, encrypted credentials, per-store agent read/edit-preparation grants, and a product edit review queue. Administrator setup fields replace environment-variable requirements.

## Authentication choice

The connector is a standalone app, so **merchant OAuth authorization-code grant** is the default. Use **client credentials** only when the app and installed stores belong to the same Shopify organization. This follows [Shopify's authentication guidance](https://shopify.dev/docs/apps/build/authentication-authorization). New setup uses the Dev Dashboard; the old admin-created custom-app token instructions do not apply to new apps.

1. Create and distribute/install a Shopify app with the appropriate Dev Dashboard configuration.
2. Enter Client ID and Secret, authentication mode, exact public HTTPS redirect URI, and a supported API version in Settings. The default is `2026-07`.
   In the Shopify Dev Dashboard, open the app, then **Versions → Create version**. The URL fields are versioned there and may not appear under the app's general Settings. Set **Application URL** to the same host as the redirect URI. For example, if the callback is `https://app.example.com/api/integrations/shopify/callback`, the Application URL must use `https://app.example.com`. A temporary preview host can work for testing, but both values must use that exact preview host; use a stable production domain before distributing the app.
   Save and release/publish that version before using its install flow; an edited draft version is not necessarily the version Shopify uses for installation.
3. Register the redirect URI and configure the same desired scopes in Shopify. Product reading is the default. Inventory items, order summaries, and reviewed product edits are optional.
4. Enter the store's canonical `name.myshopify.com` hostname and connect. OAuth users approve in Shopify; own-organization users must have installed the app first.
5. Assign agents to that particular store. Product-edit preparation requires both read access and `write_products`.

OAuth callbacks validate HMAC, a one-time state, expiry, and the exact expected shop. Token exchange requests expiring offline access and saves refresh tokens encrypted. Refresh occurs on use before expiry under a process lock; expired/revoked refresh credentials require reconnection. Client-credential connections acquire a fresh token on use near expiry. [Shopify's standalone app flow](https://shopify.dev/docs/apps/build/authentication-authorization/authenticate-standalone-apps) documents this exchange and validation.

## Supported operations

- Call `commerce_read` with `app=shopify` and `operation=list` to list stores assigned to the calling agent.
- Call `commerce_read` with `operation=shop`, `products`, `inventory`, or `orders` and the returned store domain as `account`. Inventory includes item IDs, SKUs, and tracking flags. Orders include financial and fulfillment status and totals. Use the returned cursor and Shopify search syntax to page through results.
- Call `commerce_prepare` with `app=shopify` and `operation=update_product` to propose a product title, HTML description, or tag change. The owner reviews the original and proposed values in Settings. Approval checks the current product fields and records dispatch before sending the update. Reuse the request key if the outcome is uncertain.

There is no arbitrary GraphQL tool, customer contact-data query, refund, payment, price, fulfillment, or inventory mutation. Order access depends on Shopify's permissions/data-access approval and normal order-history limits. Product edits use [Shopify's `productUpdate` mutation](https://shopify.dev/docs/api/admin-graphql/2026-07/mutations/productUpdate); variants and pricing use different mutations and are outside this implementation.

## Webhooks and deployment

Register the Settings webhook URL for `app/uninstalled`, `app/scopes_update`, and the required privacy topics (`customers/data_request`, `customers/redact`, `shop/redact`) in the Shopify app configuration. The receiver verifies the body signature and shop identity. Uninstall and shop redaction remove local credentials and edit records. Scope changes can revoke existing permissions. Reconnect the store to add permissions. The connector acknowledges customer privacy events and discards their payloads. Handle privacy requests for independent chat content, logs, and backups under your deployment's privacy policy.

Open a connected store in Settings and choose **Check store webhooks** to compare its store-level `app/uninstalled` and `app/scopes_update` subscriptions with Kageha’s saved webhook address. Shopify’s Admin API returns store-level subscriptions. Review app-wide and privacy subscriptions in the active app version in [Shopify Dev Dashboard](https://shopify.dev/docs/apps/build/webhooks/subscribe#subscription-types).

Kageha keeps short-lived receipts for Shopify deliveries with an event or delivery ID. Uninstall and scope updates use available delivery timestamps and installation identity to protect a more recent authorization. Privacy requests are handled according to their signed shop identity.

Store settings and edit review history live in the workspace database. Shopify app secrets and store tokens live in the native credential vault. Back up the workspace database and credential vault together. Disconnect locally to remove the saved grants and actions. Uninstall in Shopify to revoke access at the provider.

### Importing an existing Shopify connection

Stop the workspace backend and back up its state, native credential vault, and encrypted integration files. Use the workspace’s credential vault configuration when running the migration. Pass the previous `integrations` directory containing the private `key`, `shopify_config.enc`, and `shopify_accounts.enc` files, followed by the native workspace state directory.

```sh
kageha-loop migrate-integrations shopify /path/to/previous/integrations /path/to/native/state
```

The command reads the source snapshot and imports saved setup, stores, agent grants, and edit history. A workspace checkpoint prevents a subsequent run from recreating disconnected stores. Start the backend and verify the store list, grants, and **Check store connection** under **Settings → Integrations → Shopify**. Start any in-progress authorization again. Review edits marked uncertain in Shopify before making another change.

The previous integration directory can also contain Meta and Instagram connections. Import those separately and retain the source in the rollback backup. [Social integration migration](SOCIAL_INTEGRATIONS_DESIGN.md#importing-saved-accounts)

The application currently uses a single-owner, single-backend-worker trust model. Put Settings and agent APIs behind authenticated access. Multi-tenant hosting needs tenant-scoped credential storage and server-enforced roles before release. Configure your proxy to allow provider callbacks without exposing owner APIs.

For a downloaded or self-hosted Vite server, set `VITE_ALLOWED_HOSTS` to a comma-separated list of hostnames used by your reverse proxy. Open Settings through the workspace’s public HTTPS address and select **Use this workspace URL**, or enter the callback URL manually. Use **Check callback URL** to verify that the address reaches the current workspace from this browser, then register the exact URL in Shopify. Forward `HEAD` requests on the callback path for the check and `GET` requests for Shopify sign-in returns.

Before a live release, verify installation/distribution, OAuth and own-organization modes as applicable, token refresh, signed callbacks, scoped reads, per-store grants, uninstall, and an explicitly approved test-product edit. Confirm Shopify app review and protected data requirements for the chosen distribution. Unit tests mock Shopify and cannot establish live approval or successful installation.
