import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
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
    {
      name: "editor-inventory",
      apply: "build",
      writeBundle({ dir }, bundle) {
        if (!dir) throw new Error("Missing editor build directory");
        const names = [...Object.keys(bundle), "favicon.svg"].sort();
        const hashes = Object.fromEntries(names.map(name => [
          name, createHash("sha256").update(readFileSync(join(dir, name))).digest("hex"),
        ]));
        writeFileSync(join(dir, "editor-sha256.json"), JSON.stringify(hashes));
      },
    },
    react(),
    devOwnerPlugin(kernelUrl, process.env.KONAE_DEV_OWNER_FILE),
  ],
  cacheDir: process.env.KONAE_EDITOR_PORT ? `node_modules/.vite/editor-${process.env.KONAE_EDITOR_PORT}` : "node_modules/.vite",
  resolve: { dedupe: ["@codemirror/state", "@codemirror/view", "@codemirror/language", "@lezer/highlight"] },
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
