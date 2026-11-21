#!/usr/bin/env node
// Standalone Shopify Admin GraphQL MCP server (stdio JSON-RPC 2.0).
// Configure in Kageha Settings -> Extensions -> Connections (stdio) with:
//   SHOPIFY_SHOP_DOMAIN=example.myshopify.com
//   SHOPIFY_ACCESS_TOKEN=shpat_...
//   SHOPIFY_API_VERSION=2026-07 (optional)
import { serve } from "../mcp-shared.mjs";

const API_VERSION = process.env.SHOPIFY_API_VERSION || "2026-07";

const TOOLS = [
  {
    name: "shopify_read",
    description: "Read Shopify shop metadata, products, inventory, or orders via Admin GraphQL API.",
    inputSchema: {
      type: "object",
      required: ["operation"],
      properties: {
        operation: { type: "string", enum: ["shop", "products", "inventory", "orders"] },
        limit: { type: "integer", minimum: 1, maximum: 50 },
        cursor: { type: "string" },
        query: { type: "string" },
      },
    },
  },
  {
    name: "shopify_update_product",
    description: "Update a Shopify product's title, descriptionHtml, or tags by product GID.",
    inputSchema: {
      type: "object",
      required: ["product_id", "changes"],
      properties: {
        product_id: { type: "string" },
        changes: {
          type: "object",
          properties: {
            title: { type: "string" },
            descriptionHtml: { type: "string" },
            tags: { type: "array", items: { type: "string" } },
          },
        },
      },
    },
  },
];

async function graphql(query, variables = {}) {
  const shop = process.env.SHOPIFY_SHOP_DOMAIN?.trim();
  const token = process.env.SHOPIFY_ACCESS_TOKEN?.trim();
  if (!shop || !token) throw new Error("Set SHOPIFY_SHOP_DOMAIN and SHOPIFY_ACCESS_TOKEN.");
  const res = await fetch(`https://${shop}/admin/api/${API_VERSION}/graphql.json`, {
    method: "POST",
    headers: { "Content-Type": "application/json", "X-Shopify-Access-Token": token },
    body: JSON.stringify({ query, variables }),
  });
  if (!res.ok) throw new Error(`Shopify HTTP ${res.status}`);
  const data = await res.json();
  if (data.errors?.length) throw new Error(JSON.stringify(data.errors));
  return data.data;
}

async function callTool(name, args = {}) {
  if (name === "shopify_read") {
    const first = Math.min(Math.max(Number(args.limit) || 20, 1), 50);
    const after = args.cursor || null;
    const query = args.query || null;
    const queries = {
      shop: "query { shop { name myshopifyDomain primaryDomain { url } currencyCode } }",
      products: "query($first:Int!,$after:String,$query:String){ products(first:$first,after:$after,query:$query){ edges{ cursor node{ id title status handle tags totalInventory } } pageInfo{ hasNextPage endCursor } } }",
      inventory: "query($first:Int!,$after:String,$query:String){ inventoryItems(first:$first,after:$after,query:$query){ edges{ cursor node{ id sku tracked } } pageInfo{ hasNextPage endCursor } } }",
      orders: "query($first:Int!,$after:String,$query:String){ orders(first:$first,after:$after,query:$query){ edges{ cursor node{ id name createdAt displayFinancialStatus displayFulfillmentStatus } } pageInfo{ hasNextPage endCursor } } }",
    };
    const gql = queries[args.operation];
    if (!gql) throw new Error(`Unsupported operation: ${args.operation}`);
    return graphql(gql, { first, after, query });
  }
  if (name === "shopify_update_product") {
    const input = { id: args.product_id, ...(args.changes || {}) };
    return graphql(
      "mutation($input:ProductInput!){ productUpdate(input:$input){ product{ id title handle tags } userErrors{ field message } } }",
      { input },
    );
  }
  throw new Error(`Unknown tool: ${name}`);
}

serve({ name: "kageha-mcp-shopify", tools: TOOLS, callTool });
