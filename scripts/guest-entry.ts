import { readFile, writeFile } from "node:fs/promises";
import type { AppSettings } from "../src/lib/app-folder";
import { sourceFilesFrom } from "../src/lib/source-files";
import { createTar, readTar } from "../src/lib/tar";
import { buildLocal } from "./build-local";
import { createSourceDirectories } from "./source-tree";
import type { readFolderAssets } from "./cli-assets";
import { bunTools, checkGuestTypes } from "./guest-bun";

const guestTypeCheck = `(work, entries) => {
      const result = require("node:child_process").spawnSync("/opt/konae/bin/bun",
        ["--no-install", "--no-env-file", "--no-macros", "/inputs/recipe.mjs", "--check-types"],
        { cwd: work, input: JSON.stringify(entries), stdio: ["pipe", "inherit", "inherit"] });
      if (result.error) throw result.error;
      if (result.status !== 0) process.exit(result.status ?? 1);
    }`;

export async function main() {
  if (process.argv[2] === "--check-types") {
    try {
      await checkGuestTypes(process.cwd(), await Bun.stdin.json());
    } catch (error) {
      console.error(error instanceof Error ? error.message : error);
      process.exitCode = 1;
    }
    return;
  }
  const snapshot = readTar(await readFile("/inputs/source.tar"));
  const settingsFile = snapshot.find(file => file.path === "konae.json");
  if (!settingsFile) throw Error("The build snapshot needs konae.json.");
  const settings: AppSettings = JSON.parse(new TextDecoder().decode(settingsFile.contents));
  const sources = snapshot.filter(file => file.path.startsWith("app/"));
  const source = {
    ...sourceFilesFrom(sources.map(file => [file.path.slice(4), file.contents]), settings.sourceEncodings),
    directories: settings.directories ?? [] };
  const buildsStandard = process.argv.includes("--standard");
  const resources = (globalThis as typeof globalThis & { __KONAE_RESOURCES__: Awaited<ReturnType<typeof readFolderAssets>> }).__KONAE_RESOURCES__;
  await createSourceDirectories(process.cwd(), source.directories);
  const options = { managed: true, settings, source };
  const { entries } = await buildLocal(process.cwd(), buildsStandard ? { ...options, recipe: "standard" } : options, {
    resources: async () => ({ ...resources, guestTypeCheck }),
    tools: bunTools(source, Object.hasOwn(source.files, "tsconfig.json") ? await Bun.file("/inputs/projects.json").json() : undefined),
  });
  await writeFile("/tmp/artifacts.tar", createTar(entries));
}
