import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { build, inputs } from "./job.mjs";

const [dir, output, profile] = process.argv.slice(2);
const { createKernel } = await import(pathToFileURL(path.resolve(dir, "sdk/node.mjs")));
const assets = {};
for (const name of inputs) assets[name] = new Uint8Array(await readFile(path.join(dir, name)));
const deadline = setTimeout(() => {
  console.error("Unkernel job exceeded five minutes");
  process.exit(124);
}, 5 * 60_000);
try {
  const result = await build(createKernel, path.resolve(dir, "debian.erofs"), assets, profile);
  await writeFile(output, JSON.stringify(result));
} finally {
  clearTimeout(deadline);
}
