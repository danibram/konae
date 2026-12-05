import assert from "node:assert/strict";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { chromium } from "playwright";
import { createServer } from "vite";

const cacheDir = await mkdtemp(path.join(tmpdir(), "konae-preview-vite-"));
const server = await createServer({
  configFile: false, cacheDir, logLevel: "error",
  optimizeDeps: { entries: ["src/runtime/browser-build.ts", "src/runtime/preview.ts"], include: ["esbuild-wasm", "@babel/parser"] },
  server: { host: "127.0.0.1", port: 0 },
});
let browser;
try {
  await server.listen();
  browser = await chromium.launch({ channel: process.env.KONAE_TEST_BROWSER ?? "chrome" });
  const page = await browser.newPage();
  const url = new URL("/measure", server.resolvedUrls.local[0]).href;
  await page.route(url, route => route.fulfill({ contentType: "text/html", body: "<body><iframe></iframe></body>" }));
  await page.goto(url);
  const cases = JSON.parse(await readFile(new URL("../../kernel-rs/kernel/src/build-recipe-cases.json", import.meta.url), "utf8"));
  const runs = await page.evaluate(async (cases) => {
    const { compileProjectInBrowser, buildProjectInBrowser } = await import("/src/runtime/browser-build.ts");
    const { createPreviewDocument } = await import("/src/runtime/preview.ts");
    const frame = document.querySelector("iframe");
    const samples = [];
    for (let edit = 0; edit < 6; edit++) {
      const expected = "revision-" + edit;
      const start = performance.now();
      const project = {
        modules: {}, manifest: { visibility: "public" },
        files: { "index.html": "<main></main>", "src/main.ts": "const text: string = '" + expected + "'; document.querySelector('main').textContent = text;" },
      };
      const built = await compileProjectInBrowser(project);
      frame.srcdoc = createPreviewDocument({ ...project, files: { ...project.files, "app.js": built.script, "styles.css": built.styles } });
      while (frame.contentDocument?.querySelector("main")?.textContent !== expected) {
        if (performance.now() - start > 10000) throw Error("The new revision did not render.");
        await new Promise(resolve => requestAnimationFrame(resolve));
      }
      samples.push(Math.round(performance.now() - start));
    }
    for (const { name, files, code, message } of cases) {
      for (const build of [compileProjectInBrowser, buildProjectInBrowser]) {
        try {
          await build({ files, manifest: {} });
        } catch (error) {
          if (error.code === code && error.message === message) continue;
          throw error;
        }
        throw Error("The browser accepted the case: " + name);
      }
    }
    return samples;
  }, cases);
  assert.equal(runs.length, 6);
  console.log(JSON.stringify({ chrome: browser.version(), platform: process.platform, architecture: process.arch,
    from: "changed TS source snapshot", to: "new text observed in the visible preview iframe",
    coldWorkerMs: runs[0], residentWorkerMs: runs.slice(1) }, null, 2));
} finally {
  await browser?.close();
  await server.close();
  await rm(cacheDir, { recursive: true, force: true });
}
