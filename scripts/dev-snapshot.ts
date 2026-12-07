import { mkdir, mkdtemp, readlink, realpath, rename, rm, symlink } from "node:fs/promises";
import path from "node:path";
import { DATA_FOLDER, SETTINGS_FILE, SOURCES_FOLDER, type AppSettings, type FolderEntry } from "../src/lib/app-folder";
import { sourceContents } from "../src/lib/source-files";
import type { SourceTree } from "./source-tree";
import { writeBuildEntries } from "./standard-build";

type DevBuild = { source: SourceTree; entries: FolderEntry[] };

export async function devSnapshots(root: string, appId: string) {
  const privateRoot = path.join(root, ".konae");
  const snapshots = path.join(privateRoot, "dev-snapshots");
  const kernel = path.join(privateRoot, "kernel");
  const link = path.join(kernel, "apps", appId);
  let active: string | undefined;

  async function pointAt(target: string) {
    const temporary = path.join(kernel, `.dev-app-${crypto.randomUUID()}`);
    await symlink(target, temporary, "dir");
    try {
      await rename(temporary, link);
    } catch (error) {
      await rm(temporary, { force: true }).catch(() => {});
      throw error;
    }
  }

  const current = path.resolve(path.dirname(link), await readlink(link));
  const physicalRoot = await realpath(root);
  const physicalTarget = await realpath(current).catch((error: NodeJS.ErrnoException) => {
    if (error.code !== "ENOENT") throw error;
    return current;
  });
  if (physicalTarget !== physicalRoot) {
    const snapshotRoot = await realpath(snapshots).catch((error: NodeJS.ErrnoException) => {
      if (error.code !== "ENOENT") throw error;
      return path.join(physicalRoot, ".konae", "dev-snapshots");
    });
    const managed = path.dirname(physicalTarget) === snapshotRoot || path.dirname(current) === snapshots;
    if (!managed || !path.basename(current).startsWith("app-")) {
      throw Error(`The local Kernel for ${appId} already points to another app folder.`);
    }
    await pointAt(root);
  }
  await rm(snapshots, { recursive: true, force: true });
  await mkdir(snapshots, { mode: 0o700 });
  await mkdir(path.join(root, DATA_FOLDER), { recursive: true });

  return {
    async prepare(settings: AppSettings, build: DevBuild) {
      const directory = await mkdtemp(path.join(snapshots, "app-"));
      try {
        await mkdir(path.join(directory, SOURCES_FOLDER));
        for (const name of build.source.directories) {
          await mkdir(path.join(directory, SOURCES_FOLDER, name), { recursive: true });
        }
        await writeBuildEntries(directory, [
          { path: SETTINGS_FILE, contents: JSON.stringify(settings, null, 2) },
          ...Object.keys(build.source.files).map(file => ({
            path: `${SOURCES_FOLDER}/${file}`, contents: sourceContents(build.source, file),
          })),
          ...build.entries,
        ]);
        await symlink(path.join(root, DATA_FOLDER), path.join(directory, DATA_FOLDER), "dir");
        await symlink(privateRoot, path.join(directory, ".konae"), "dir");
        return directory;
      } catch (error) {
        await rm(directory, { recursive: true, force: true });
        throw error;
      }
    },
    async activate(directory?: string) {
      await pointAt(directory ?? root);
      active = directory;
    },
    async discard(directory: string) {
      if (directory === active) throw Error("The running development Kernel still uses this snapshot.");
      await rm(directory, { recursive: true, force: true }).catch(error => {
        console.warn(`Could not remove the inactive development snapshot ${directory}.`, error);
      });
    },
    async close() {
      if (active) await pointAt(root);
      await rm(snapshots, { recursive: true, force: true });
    },
  };
}
