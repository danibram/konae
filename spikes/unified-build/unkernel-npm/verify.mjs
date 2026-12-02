import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { createReadStream } from "node:fs";
import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { chromium } from "playwright";
import { inputs } from "./job.mjs";

const [dir, out, profile = "fixture"] = process.argv.slice(2);
const results = { inputs: {}, runs: [] };
for (const name of ["sdk/unkernel.wasm", "debian.erofs", ...inputs]) {
  const sha = createHash("sha256");
  for await (const chunk of createReadStream(path.join(dir, name))) sha.update(chunk);
  results.inputs[name] = sha.digest("hex");
}
const browser = await chromium.launch({ channel: "chrome" });
try {
  results.chrome = browser.version();
  for (const host of ["mac", "linux", "chrome"]) {
    const { phases, buildMs, versions, files } = JSON.parse(await readFile(path.join(out, host + ".json")));
    const hashes = {};
    for (const [name, data] of Object.entries(files)) {
      hashes[name] = createHash("sha256").update(Buffer.from(data, "base64")).digest("hex");
    }
    assert.deepEqual(versions, ["v26.0.0", "11.12.1", "aarch64"]);
    assert.ok(Object.keys(files).length > 0);
    if (results.files) assert.deepEqual(hashes, results.files, host);
    results.files = hashes;

    const checks = ["guestRules"];
    results.runs.push({ host, versions, buildMs, phases, checks });
    if (profile !== "fixture") continue;
    assert.ok(phases.emptyCache >= 0);
    const page = await browser.newPage({ serviceWorkers: "block" });
    try {
      await page.route("**/*", route => {
        const { origin, pathname } = new URL(route.request().url());
        if (origin !== "http://fixture.test") return route.abort();
        const name = "dist" + (pathname === "/" ? "/index.html" : pathname);
        const data = files[name];
        if (!data) return route.fulfill({ status: 404 });
        return route.fulfill({
          body: Buffer.from(data, "base64"),
          contentType: name.endsWith(".html") ? "text/html" : "application/javascript"
        });
      });
      await page.goto("http://fixture.test/");
      await page.getByText("App compilada en Unkernel", { exact: true }).waitFor({ timeout: 5000 });
    } finally {
      await page.close();
    }
    checks.push("dom", "emptyCache");
  }
} finally {
  await browser.close();
}
await writeFile(path.join(out, "results.json"), JSON.stringify(results, null, 2) + "\n");
