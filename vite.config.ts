import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { fileURLToPath } from "node:url";
import { devOwnerPlugin } from "./scripts/dev-owner";
import { appBuildSupportModule } from "./scripts/app-build-support";

const editorFramingHeaders = { "Content-Security-Policy": "frame-ancestors 'none'", "X-Frame-Options": "DENY" };
const kernelUrl = process.env.KONAE_KERNEL_URL ?? "http://127.0.0.1:8787";
const appBuildSupportFile = fileURLToPath(new URL("./src/lib/app-build-support.ts", import.meta.url));

export default defineConfig({
  plugins: [
    {
      name: "app-build-support",
      load(id) {
        if (id === appBuildSupportFile) return appBuildSupportModule();
      },
    },
    react(),
    devOwnerPlugin(kernelUrl, process.env.KONAE_DEV_OWNER_FILE),
  ],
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
