import { lstat, readFile, realpath } from "node:fs/promises";
import path from "node:path";
import { BUILD_PROJECT_FILE, BUILD_SOURCE_PREFIX, buildProjectEntries, parseBuildDeclaration } from "./build-project";
import { readSourceTree } from "../../scripts/source-tree";
import { utf8Text } from "./source-files";
import type { FolderEntry } from "./app-folder";

export async function buildProjectEntriesFromDisk(appRoot: string): Promise<FolderEntry[]> {
  const manifestPath = path.join(appRoot, BUILD_PROJECT_FILE);
  const manifestInfo = await lstat(manifestPath).catch((error: NodeJS.ErrnoException) => error.code === "ENOENT" ? undefined : Promise.reject(error));
  if (!manifestInfo) return [];
  if (!manifestInfo.isFile() || manifestInfo.isSymbolicLink()) throw new Error(`app/${BUILD_PROJECT_FILE} must be a regular file, not a symbolic link.`);
  const raw = utf8Text(await readFile(manifestPath));
  if (raw === null) throw new Error(`app/${BUILD_PROJECT_FILE} must be UTF-8 text.`);
  const manifest = parseBuildDeclaration(raw);
  for (const file of manifest.files) {
    const relative = `${BUILD_SOURCE_PREFIX}${file}`;
    try {
      await assertRegularPath(appRoot, relative);
    } catch (error) {
      if (!(error instanceof Error && "code" in error && error.code === "ENOENT")) throw error;
      throw new Error(`app/${BUILD_PROJECT_FILE} names missing or invalid source app/${relative}.`);
    }
  }
  return buildProjectEntries(await readSourceTree(appRoot));
}

async function assertRegularPath(root: string, relative: string) {
  let current = path.resolve(root);
  for (const part of relative.split("/")) {
    current = path.join(current, part);
    const info = await lstat(current);
    if (info.isSymbolicLink()) throw new Error(`Build source app/${relative} traverses a symbolic link.`);
  }
  const info = await lstat(current);
  if (!info.isFile()) throw new Error(`Build source app/${relative} is not a regular file.`);
  const realRoot = await realpath(root);
  const realFile = await realpath(current);
  if (!realFile.startsWith(`${realRoot}${path.sep}`)) throw new Error(`Build source app/${relative} leaves the app folder.`);
}
