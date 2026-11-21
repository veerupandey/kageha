#!/usr/bin/env node
// Standalone Media & News MCP server (news_search, storefront_image_fetch, generate_video).
// Configure in Kageha Settings -> Extensions -> Connections (stdio).
import { serve } from "../mcp-shared.mjs";

const TOOLS = [
  {
    name: "news_search",
    description: "Search recent news headlines via Google News RSS.",
    inputSchema: {
      type: "object",
      required: ["query"],
      properties: {
        query: { type: "string" },
        limit: { type: "integer", minimum: 1, maximum: 20 },
      },
    },
  },
  {
    name: "storefront_image_fetch",
    description: "Extract Open Graph / JSON-LD product image URLs from a public HTTPS storefront page.",
    inputSchema: {
      type: "object",
      required: ["product_url"],
      properties: {
        product_url: { type: "string" },
      },
    },
  },
  {
    name: "generate_video",
    description: "Submit a video generation request via Google Gemini API (requires GEMINI_API_KEY).",
    inputSchema: {
      type: "object",
      required: ["prompt"],
      properties: {
        prompt: { type: "string" },
        model: { type: "string" },
        aspect_ratio: { type: "string", enum: ["9:16", "16:9"] },
      },
    },
  },
];

async function callTool(name, args = {}) {
  if (name === "news_search") {
    const q = encodeURIComponent(String(args.query || "").trim());
    const limit = Math.min(Math.max(Number(args.limit) || 8, 1), 20);
    const res = await fetch(`https://news.google.com/rss/search?q=${q}&hl=en-US&gl=US&ceid=US:en`);
    if (!res.ok) throw new Error(`News HTTP ${res.status}`);
    const xml = await res.text();
    const items = [];
    for (const match of xml.matchAll(/<item>([\s\S]*?)<\/item>/g)) {
      if (items.length >= limit) break;
      const block = match[1];
      const tag = (t) => (block.match(new RegExp(`<${t}[^>]*>([\\s\\S]*?)</${t}>`))?.[1] || "").replace(/<!\[CDATA\[|\]\]>/g, "").trim();
      items.push({ title: tag("title"), link: tag("link"), pubDate: tag("pubDate"), source: tag("source") });
    }
    return { query: args.query, items };
  }
  if (name === "storefront_image_fetch") {
    const url = new URL(String(args.product_url || ""));
    if (url.protocol !== "https:") throw new Error("Only public HTTPS URLs are supported.");
    const res = await fetch(url, { headers: { "User-Agent": "Kageha-MCP-Media/1.0" } });
    if (!res.ok) throw new Error(`HTTP ${res.status}`);
    const html = await res.text();
    const og = [...html.matchAll(/<meta[^>]+property=["']og:image["'][^>]+content=["']([^"']+)["']/gi)].map((m) => m[1]);
    return { product_url: url.toString(), images: [...new Set(og)].slice(0, 10) };
  }
  if (name === "generate_video") {
    const key = process.env.GEMINI_API_KEY?.trim();
    if (!key) throw new Error("Set GEMINI_API_KEY to use Gemini video generation.");
    const model = args.model || "veo-3.0-generate-preview";
    const res = await fetch(`https://generativelanguage.googleapis.com/v1beta/models/${encodeURIComponent(model)}:predictLongRunning`, {
      method: "POST",
      headers: { "Content-Type": "application/json", "x-goog-api-key": key },
      body: JSON.stringify({ instances: [{ prompt: String(args.prompt || "") }], parameters: { aspectRatio: args.aspect_ratio || "16:9" } }),
    });
    const text = await res.text();
    if (!res.ok) throw new Error(`Gemini HTTP ${res.status}: ${text.slice(0, 300)}`);
    return JSON.parse(text);
  }
  throw new Error(`Unknown tool: ${name}`);
}

serve({ name: "kageha-mcp-media", tools: TOOLS, callTool });
