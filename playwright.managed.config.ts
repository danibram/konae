import { tmpdir } from "node:os";
import path from "node:path";
import { defineConfig } from "playwright/test";

const editor = new URL(process.env.KONAE_MANAGED_EDITOR_URL ?? `http://127.0.0.1:${process.env.KONAE_MANAGED_EDITOR_PORT ?? 4189}`);
const kernel = new URL(process.env.KONAE_MANAGED_KERNEL_URL ?? "http://127.0.0.1:8899");
for (const url of [editor, kernel]) {
  if (!["localhost", "127.0.0.1", "[::1]"].includes(url.hostname)) {
    throw new Error("Run the managed build suite against a disposable loopback installation.");
  }
}

export default defineConfig({
  testDir: "./tests/e2e",
  testMatch: "managed-build.e2e.ts",
  outputDir: path.join(process.env.BB_THREAD_STORAGE ?? tmpdir(), "managed-playwright", String(process.pid)),
  workers: 1,
  timeout: 360_000,
  expect: { timeout: 20_000 },
  use: {
    baseURL: editor.origin,
    channel: process.env.KONAE_TEST_BROWSER_CHANNEL ?? "chrome",
    viewport: { width: 1440, height: 960 },
  },
  webServer: process.env.KONAE_MANAGED_EDITOR_URL ? undefined : {
    command: `bun run dev -- --host 127.0.0.1 --port ${editor.port} --strictPort`,
    env: { KONAE_KERNEL_URL: kernel.origin, KONAE_DEV_OWNER_FILE: "" },
    url: editor.origin,
    reuseExistingServer: false,
  },
});
