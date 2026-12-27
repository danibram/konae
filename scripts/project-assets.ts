import { createHash } from "node:crypto";
import { lstat, readFile, readdir } from "node:fs/promises";
import path from "node:path";
import { resolveReference, scanCss, scanHtml, type StaticArtifact } from "../src/lib/static-artifact.js";
import { checkAssetSize, encodeAssetBundle, type Asset } from "../src/lib/project-assets";

export type Assets = { directory: string; files: Asset[]; digest: string };

const hash = (bytes: Uint8Array | string) => createHash("sha256").update(bytes).digest("hex");

export async function readAssets(root: string): Promise<Assets | undefined> {
  const directory = path.join(root, "assets");
  const stat = await lstat(directory).catch(error => {
    if (error.code !== "ENOENT") throw error;
  });
  if (!stat) return;
  if (!stat.isDirectory()) throw Error("assets/ must be a directory without symbolic links.");
  const files: Asset[] = [];
  let total = 0;
  const seen = new Set<string>();
  async function visit(prefix: string) {
    for (const entry of await readdir(path.join(directory, prefix), { withFileTypes: true })) {
      const key = prefix + entry.name;
      if (entry.name === ".DS_Store") continue;
      if (entry.name.startsWith(".") || /[\\:?#%\x00-\x1f\x7f]/.test(key) || Buffer.byteLength(key) > 512 || key.split("/").length > 32) {
        throw Error(`Invalid asset path assets/${key}.`);
      }
      if (entry.isDirectory()) {
        await visit(key + "/");
        continue;
      }
      if (!entry.isFile()) throw Error(`assets/${key} must be a regular file. Symbolic links are not allowed.`);
      if (/\.(html?|xhtml|[cm]?js|css|wasm)$/i.test(key)) throw Error(`Move assets/${key} into the app build. assets/ cannot contain code.`);
      if (seen.has(key.toLowerCase())) throw Error(`Duplicate assets/${key}.`);
      seen.add(key.toLowerCase());
      const file = path.join(directory, key);
      const { size } = await lstat(file);
      total += size;
      checkAssetSize(files.length + 1, total);
      files.push({ path: key, size, sha256: hash(await readFile(file)) });
    }
  }
  await visit("");
  files.sort((a, b) => Buffer.compare(Buffer.from(a.path), Buffer.from(b.path)));
  return { directory, files, digest: hash(JSON.stringify(files)) };
}

/** The guest cannot see assets/, so the pages it built are checked against the folder here. */
export function checkAssetReferences(artifact: StaticArtifact, assets?: Assets) {
  const held = new Set([...Object.keys(artifact.files), ...(assets?.files ?? []).map(file => "assets/" + file.path)]);
  const check = (raw: string, from: string) => {
    let target: string | null;
    try { target = resolveReference(raw, from); }
    // A page with a declared path climbs out of its folder to reach the root.
    catch { target = resolveReference(raw.trim().replace(/^(?:\.\.?\/)+/, "/"), from); }
    if (target?.startsWith("assets/") && !held.has(target)) throw Error(`${from} references ${raw}, but the Capsule holds no ${target}.`);
  };
  for (const [file, text] of Object.entries(artifact.files)) {
    if (artifact.encodings?.[file]) continue;
    if (file.endsWith(".html")) scanHtml(text, file, check);
    else if (file.endsWith(".css")) scanCss(text, file, check);
  }
}

async function contents(assets: Assets, file: Asset) {
  const target = path.join(assets.directory, file.path);
  if (!(await lstat(target)).isFile()) throw Error(`Expected a regular file at assets/${file.path}.`);
  const bytes = await readFile(target);
  if (bytes.length !== file.size || hash(bytes) !== file.sha256) throw Error(`assets/${file.path} changed while reading it.`);
  return bytes;
}

export async function assetEntries(assets?: Assets) {
  const entries = [];
  if (assets) for (const file of assets.files) entries.push({ path: "assets/" + file.path, contents: await contents(assets, file) });
  return entries;
}

export async function assetBundle(assets?: Assets, files: Record<string, string> = {}) {
  if (!assets) return;
  return encodeAssetBundle(assets.files, file => contents(assets, file), files);
}
