import { defineConfig, type ProxyOptions } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";
import type { IncomingMessage, ServerResponse } from "node:http";

const backendUrl = process.env.KAGEHA_WEBUI_BACKEND_URL || "http://127.0.0.1:8788";
const allowedHosts = process.env.VITE_ALLOWED_HOSTS
  ? process.env.VITE_ALLOWED_HOSTS.split(",").map((h) => h.trim()).filter(Boolean)
  : true;

const proxyConfig: Record<string, ProxyOptions> = {
  "/login": { target: backendUrl, changeOrigin: true, xfwd: true },
  "/logout": { target: backendUrl, changeOrigin: true, xfwd: true },
  "/api/live/ws": { target: backendUrl, ws: true, changeOrigin: false },
  "/api": {
    target: backendUrl,
    changeOrigin: true,
    xfwd: true,
    ws: true,
    timeout: 0,
    proxyTimeout: 0,
    configure: (proxy) => {
      proxy.on(
        "proxyRes",
        (
          proxyRes: IncomingMessage,
          _req: IncomingMessage,
          res: ServerResponse & { flush?: () => void },
        ) => {
          const ctype = String(proxyRes.headers["content-type"] || "");
          if (!ctype.includes("text/event-stream") && !ctype.includes("multipart/x-mixed-replace")) {
            return;
          }
          res.setHeader("Cache-Control", "no-cache, no-transform");
          res.setHeader("X-Accel-Buffering", "no");
          const flush = () => {
            if (typeof res.flush === "function") res.flush();
          };
          proxyRes.on("data", flush);
        },
      );
    },
  },
};

export default defineConfig({
  plugins: [react(), tailwindcss()],
  server: {
    port: 5173,
    allowedHosts,
    proxy: proxyConfig,
  },
  preview: {
    port: 5173,
    allowedHosts,
    proxy: proxyConfig,
  },
  build: {
    outDir: "dist",
    emptyOutDir: true,
    sourcemap: false,
    rolldownOptions: {
      output: {
        codeSplitting: {
          groups: [
            { name: "react-vendor", test: /node_modules\/(react|react-dom|scheduler)\// },
            { name: "markdown", test: /node_modules\/(marked|dompurify)/ },
            { name: "highlight", test: /node_modules\/highlight\.js/ },
            { name: "katex", test: /node_modules\/katex/ },
          ],
        },
      },
    },
    chunkSizeWarningLimit: 1500,
  },
});
