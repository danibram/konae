import { createHash } from "node:crypto";
import { readFile, readdir } from "node:fs/promises";
import path from "node:path";
import { sourceDigest } from "../src/deployments/source-digest";
import { skippedName } from "../src/lib/source-rules";
import { sourceFilesFrom, type SourceFiles } from "../src/lib/source-files";

type SourceTree = SourceFiles & { directories: string[] };

export async function readSourceTree(directory: string): Promise<SourceTree> {
  const directories: string[] = [];
  const files: [string, Uint8Array][] = [];
  await visit("");
  return { ...sourceFilesFrom(files), directories };

  async function visit(prefix: string) {
    for (const entry of await readdir(path.join(directory, prefix), { withFileTypes: true })) {
      if (skippedName(entry.name)) continue;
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

export async function fingerprintSourceTree(tree: SourceTree) {
  const files = await sourceDigest(tree);
  const treeDigest = createHash("sha256").update(JSON.stringify([files, [...tree.directories].sort()])).digest("hex");
  return { sourceDigest: files, treeDigest };
}
