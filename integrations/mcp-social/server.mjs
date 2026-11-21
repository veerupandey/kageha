#!/usr/bin/env node
// Standalone Social MCP server (Meta Facebook/Instagram, LinkedIn, X/Twitter).
// Configure in Kageha Settings -> Extensions -> Connections (stdio) with env tokens:
//   META_ACCESS_TOKEN, META_ACCOUNT_ID (for Facebook Page / Instagram)
//   LINKEDIN_ACCESS_TOKEN (for LinkedIn OpenID userinfo)
//   X_BEARER_TOKEN (for X API v2 reads/search)
import { serve } from "../mcp-shared.mjs";

const TOOLS = [
  {
    name: "meta_read",
    description: "Read Facebook Page or Instagram professional account graph endpoints.",
    inputSchema: {
      type: "object",
      required: ["edge"],
      properties: {
        account_id: { type: "string" },
        edge: { type: "string", description: "Graph edge such as posts, media, comments, insights, conversations." },
        fields: { type: "string" },
        limit: { type: "integer", minimum: 1, maximum: 50 },
      },
    },
  },
  {
    name: "linkedin_profile",
    description: "Read the authorized LinkedIn profile via OpenID userinfo.",
    inputSchema: { type: "object", properties: {} },
  },
  {
    name: "x_search",
    description: "Search recent posts on X (Twitter) API v2.",
    inputSchema: {
      type: "object",
      required: ["query"],
      properties: {
        query: { type: "string" },
        max_results: { type: "integer", minimum: 10, maximum: 100 },
      },
    },
  },
];

async function fetchJson(url, headers = {}) {
  const res = await fetch(url, { headers });
  const text = await res.text();
  if (!res.ok) throw new Error(`HTTP ${res.status}: ${text.slice(0, 300)}`);
  return JSON.parse(text);
}

async function callTool(name, args = {}) {
  if (name === "meta_read") {
    const token = process.env.META_ACCESS_TOKEN?.trim();
    const account = (args.account_id || process.env.META_ACCOUNT_ID || "").trim();
    if (!token || !account) throw new Error("Set META_ACCESS_TOKEN and account_id (or META_ACCOUNT_ID).");
    const params = new URLSearchParams({ access_token: token, limit: String(args.limit || 20) });
    if (args.fields) params.set("fields", args.fields);
    const edge = String(args.edge || "").replace(/^\/+/, "");
    return fetchJson(`https://graph.facebook.com/v21.0/${encodeURIComponent(account)}/${edge}?${params}`);
  }
  if (name === "linkedin_profile") {
    const token = process.env.LINKEDIN_ACCESS_TOKEN?.trim();
    if (!token) throw new Error("Set LINKEDIN_ACCESS_TOKEN.");
    return fetchJson("https://api.linkedin.com/v2/userinfo", { Authorization: `Bearer ${token}` });
  }
  if (name === "x_search") {
    const token = process.env.X_BEARER_TOKEN?.trim();
    if (!token) throw new Error("Set X_BEARER_TOKEN.");
    const params = new URLSearchParams({
      query: String(args.query || ""),
      max_results: String(Math.min(Math.max(Number(args.max_results) || 10, 10), 100)),
    });
    return fetchJson(`https://api.x.com/2/tweets/search/recent?${params}`, { Authorization: `Bearer ${token}` });
  }
  throw new Error(`Unknown tool: ${name}`);
}

serve({ name: "kageha-mcp-social", tools: TOOLS, callTool });
