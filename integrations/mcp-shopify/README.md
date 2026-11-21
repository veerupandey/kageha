# Shopify MCP Server

Standalone stdio MCP server for Shopify Admin GraphQL reads and product updates, extracted from `kageha-loop`.

## Setup in Kageha

Add a stdio MCP server in **Settings -> Extensions -> Connections**:
- **Command**: `node`
- **Args**: `["integrations/mcp-shopify/server.mjs"]`
- **Env**:
  - `SHOPIFY_SHOP_DOMAIN`: `your-store.myshopify.com`
  - `SHOPIFY_ACCESS_TOKEN`: Admin API access token
  - `SHOPIFY_API_VERSION`: optional (defaults to `2026-07`)
