import { createHash } from "node:crypto";
import { mkdir, readFile, readdir } from "node:fs/promises";
import path from "node:path";
import { sourceDigest } from "../src/deployments/source-digest-identity";
import { skippedName } from "../src/lib/source-rules";
import { SOURCES_FOLDER, sourceFilesFrom, type SourceFiles } from "../src/lib/source-files";

export type SourceTree = SourceFiles & { directories: string[] };

export async function readSourceTree(directory: string, declared?: SourceFiles["encodings"], { includeAll = false } = {}): Promise<SourceTree> {
  const directories: string[] = [];
  const files: [string, Uint8Array][] = [];
  await visit("");
  return { ...sourceFilesFrom(files, declared), directories };

  async function visit(prefix: string) {
    for (const entry of await readdir(path.join(directory, prefix), { withFileTypes: true })) {
      if (!includeAll && skippedName(entry.name)) continue;
      const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
      if (entry.isDirectory()) {
        directories.push(relative);
        await visit(relative);
      } else if (entry.isFile()) {
        files.push([relative, await readFile(path.join(directory, relative))]);
      }
    }
  }
}

export async function createSourceDirectories(root: string, directories: readonly string[] = []) {
  for (const directory of directories) await mkdir(path.join(root, SOURCES_FOLDER, directory), { recursive: true });
}

export async function fingerprintSourceTree(tree: SourceTree) {
  const files = await sourceDigest(tree);
  const treeDigest = createHash("sha256").update(JSON.stringify([files, [...tree.directories].sort()])).digest("hex");
  return { sourceDigest: files, treeDigest };
}

export function exportDirectories(declared: string[] | undefined, source: { files: Record<string, string>; directories: string[] }) {
  if (declared !== undefined && !Array.isArray(declared)) throw new Error("konae.json directories must be an array of app directory paths.");
  const parents = new Set<string>();
  for (const entry of [...Object.keys(source.files), ...source.directories]) {
    const slash = entry.lastIndexOf("/");
    if (slash !== -1) parents.add(entry.slice(0, slash));
  }
  const empty = source.directories.filter(directory => !parents.has(directory));
  if (!declared && !empty.length) return undefined;
  return [...new Set([...(declared ?? []), ...empty])].sort();
}
