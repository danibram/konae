import path from "node:path";
import { readdir, writeFile } from "node:fs/promises";
import { chromium } from "playwright";
import { inputs } from "./job.mjs";

const [dir, output, profile = "fixture"] = process.argv.slice(2);
const files = new Map([["/job.mjs", path.join(import.meta.dir, "job.mjs")]]);
for (const name of [...inputs, "debian.erofs"]) files.set("/" + name, path.join(dir, name));
const sdk = path.join(dir, "sdk");
for (const name of await readdir(sdk, { recursive: true })) {
  if (/\.(mjs|wasm)$/.test(name)) files.set("/sdk/" + name, path.join(sdk, name));
}
const server = Bun.serve({
  hostname: "127.0.0.1", port: 0,
  fetch(req) {
    const key = new URL(req.url).pathname;
    const headers = {
      "Cross-Origin-Opener-Policy": "same-origin",
      "Cross-Origin-Embedder-Policy": "require-corp"
    };
    if (key === "/favicon.ico") return new Response(null, { status: 204 });
    if (key === "/") return new Response("<!doctype html><title>Unkernel</title>", {
      headers: { ...headers, "Content-Type": "text/html" }
    });
    if (!files.has(key)) return new Response(null, { status: 404 });
    const file = Bun.file(files.get(key));
    headers["Content-Type"] = key.endsWith(".mjs") ? "application/javascript" : file.type;
    headers["Accept-Ranges"] = "bytes";
    const range = req.headers.get("range")?.match(/^bytes=(\d+)-(\d*)$/);
    if (!range) return new Response(file, { headers });
    const lo = Number(range[1]);
    const hi = range[2] ? Math.min(Number(range[2]), file.size - 1) : file.size - 1;
    if (lo > hi) return new Response(null, { status: 416 });
    headers["Content-Range"] = `bytes ${lo}-${hi}/${file.size}`;
    return new Response(file.slice(lo, hi + 1), { status: 206, headers });
  }
});
const browser = await chromium.launch({ channel: "chrome" });
const deadline = setTimeout(() => browser.close(), 5 * 60_000);
try {
  const page = await browser.newPage();
  page.on("console", msg => console.log(msg.text()));
  await page.goto(server.url.href);
  const result = await page.evaluate(async profile => {
    const { build, inputs } = await import("/job.mjs");
    const { createKernel } = await import("/sdk/web.mjs");
    const assets = {};
    for (const name of inputs) {
      const response = await fetch("/" + name);
      if (!response.ok) throw Error(name + " " + response.status);
      assets[name] = new Uint8Array(await response.arrayBuffer());
    }
    return build(createKernel, location.origin + "/debian.erofs", assets, profile);
  }, profile);
  await writeFile(output, JSON.stringify(result));
} finally {
  clearTimeout(deadline);
  await browser.close();
  server.stop(true);
}
