import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { devOwnerPlugin } from "./scripts/dev-owner";

const editorFramingHeaders = { "Content-Security-Policy": "frame-ancestors 'none'", "X-Frame-Options": "DENY" };
const kernelUrl = process.env.KONAE_KERNEL_URL ?? "http://127.0.0.1:8787";

export default defineConfig({
  plugins: [react(), devOwnerPlugin(kernelUrl, process.env.KONAE_DEV_OWNER_FILE)],
  optimizeDeps: { entries: ["index.html"] },
  preview: { headers: editorFramingHeaders },
  server: {
    port: 4173,
    headers: editorFramingHeaders,
    proxy: {
      "/mcp": { target: kernelUrl, changeOrigin: false },
      "/_konae": { target: kernelUrl, changeOrigin: false },
      "/.well-known": { target: kernelUrl, changeOrigin: false },
      "/oauth": { target: kernelUrl, changeOrigin: false },
    },
  },
});
