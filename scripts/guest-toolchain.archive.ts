import { Gzip } from "fflate";
import { tarHeader, tarPadding } from "../src/lib/tar";
import manifest from "./guest-toolchain.manifest.json";

type Archive = keyof typeof manifest.archives;
function destination(archive: Archive, file: string) {
  const relative = file.slice(file.indexOf("/") + 1);
  switch (archive) {
    case "node":
      if (relative === "LICENSE") return "licenses/node";
      if (relative === "bin/node" || relative.startsWith("lib/node_modules/npm/")) return relative;
      break;
    case "esbuild-linux-arm64":
      if (relative === "bin/esbuild") return relative;
      break;
    default:
      return `node_modules/${archive}/${relative}`;
  }
}

export async function packTools(getArchive: (name: Archive) => Promise<Uint8Array>, signal: AbortSignal, profile: "npm" | "custom") {
  const chunks: Uint8Array[] = [];
  const gzip = new Gzip({ level: 1, mtime: 0 }, bytes => chunks.push(bytes));
  const add = (name: string, bytes: Uint8Array, executable: boolean) => {
    gzip.push(tarHeader(name, bytes.length, executable ? 0o755 : 0o644));
    gzip.push(bytes);
    gzip.push(new Uint8Array(tarPadding(bytes.length)));
  };

  for (const archive of Object.keys(manifest.archives) as Archive[]) {
    if (profile !== "custom" && archive.startsWith("esbuild")) continue;
    const files = await new Bun.Archive(await getArchive(archive)).files();
    for (const file of [...files.keys()].sort()) {
      signal.throwIfAborted();
      const name = destination(archive, file);
      if (name) add(name, await files.get(file)!.bytes(), /(^|\/)bin\//.test(name));
    }
  }
  for (const [command, script] of Object.entries({
    npm: "../lib/node_modules/npm/bin/npm-cli.js",
    npx: "../lib/node_modules/npm/bin/npx-cli.js",
    tsc: "../node_modules/typescript/bin/tsc",
  })) {
    add(`bin/${command}`, new TextEncoder().encode(`#!/usr/bin/env node\nrequire(${JSON.stringify(script)});\n`), true);
  }
  gzip.push(new Uint8Array(1024), true);
  return Buffer.concat(chunks);
}
