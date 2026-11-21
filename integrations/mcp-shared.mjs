import readline from "node:readline";

export function serve({ name, tools, callTool }) {
  const rl = readline.createInterface({ input: process.stdin, crlfDelay: Infinity });
  const send = (msg) => process.stdout.write(`${JSON.stringify(msg)}\n`);

  rl.on("line", async (line) => {
    if (!line.trim()) return;
    let req;
    try { req = JSON.parse(line); } catch { return; }
    if (req.id === undefined) return;
    try {
      if (req.method === "initialize") {
        return send({ jsonrpc: "2.0", id: req.id, result: { protocolVersion: "2024-11-05", capabilities: { tools: {} }, serverInfo: { name, version: "1.0.0" } } });
      }
      if (req.method === "tools/list") {
        return send({ jsonrpc: "2.0", id: req.id, result: { tools } });
      }
      if (req.method === "tools/call") {
        const out = await callTool(req.params?.name, req.params?.arguments);
        return send({ jsonrpc: "2.0", id: req.id, result: { content: [{ type: "text", text: JSON.stringify(out) }] } });
      }
      send({ jsonrpc: "2.0", id: req.id, error: { code: -32601, message: "Method not found" } });
    } catch (err) {
      send({ jsonrpc: "2.0", id: req.id, error: { code: -32000, message: err.message } });
    }
  });
}
