# Social MCP Server (Meta, LinkedIn, X)

Standalone stdio MCP server for Facebook Pages, Instagram professional accounts, LinkedIn, and X/Twitter, extracted from `kageha-loop`.

## Setup in Kageha

Add a stdio MCP server in **Settings -> Extensions -> Connections**:
- **Command**: `node`
- **Args**: `["integrations/mcp-social/server.mjs"]`
- **Env** (configure only the platforms you use):
  - `META_ACCESS_TOKEN`, `META_ACCOUNT_ID`
  - `LINKEDIN_ACCESS_TOKEN`
  - `X_BEARER_TOKEN`
