import { mkdirSync, symlinkSync } from "node:fs";
import { readFile, symlink } from "node:fs/promises";
import path from "node:path";

const modules = path.resolve(import.meta.dir, "../node_modules");

export function linkBuildTools(folder: string) {
  const target = path.join(folder, "node_modules");
  mkdirSync(target);
  for (const name of ["esbuild", "typescript"]) {
    symlinkSync(path.join(modules, name), path.join(target, name), "dir");
  }
}

export async function provideLocalAppDependencies(folder: string) {
  process.env.NPM_CONFIG_USERCONFIG = "/dev/null";
  const manifest = JSON.parse(await readFile(path.join(folder, "package.json"), "utf8")) as { devDependencies?: Record<string, string> };
  const expected = manifest.devDependencies?.esbuild;
  if (!expected) throw Error("The initialized app does not declare esbuild.");

  const installed = JSON.parse(await readFile(path.join(modules, "esbuild/package.json"), "utf8")) as { version?: string };
  if (installed.version !== expected) {
    throw Error(`The initialized app needs esbuild ${expected}, but the repository has ${installed.version ?? "no version"}.`);
  }
  await symlink(modules, path.join(folder, "node_modules"), "dir");
}
