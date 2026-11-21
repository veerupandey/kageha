# Media & News MCP Server

Standalone stdio MCP server for vertical media and news tools (`news_search`, `storefront_image_fetch`, `generate_video`), extracted from `kageha-loop`.

Creative workflows (product cutouts, Instagram carousels, product video production, and creative tool discovery) remain available through skills under `resources/skills/` (`instagram-carousel-prompt-writer`, `product-video-producer`, `creative-tool-catalog`) using shell/Python or this MCP server.

## Setup in Kageha

Add a stdio MCP server in **Settings -> Extensions -> Connections**:
- **Command**: `node`
- **Args**: `["integrations/mcp-media/server.mjs"]`
- **Env**:
  - `GEMINI_API_KEY`: optional (only required for `generate_video`)
