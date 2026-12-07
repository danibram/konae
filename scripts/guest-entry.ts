import { readFile, writeFile } from "node:fs/promises";
import type { AppSettings } from "../src/lib/app-folder";
import { sourceFilesFrom } from "../src/lib/source-files";
import { createTar, readTar } from "../src/lib/tar";
import { buildLocal } from "./konae";

export async function main() {
  const snapshot = readTar(await readFile("/inputs/source.tar"));
  const settingsFile = snapshot.find(file => file.path === "konae.json");
  if (!settingsFile) throw Error("The build snapshot needs konae.json.");
  const settings: AppSettings = JSON.parse(new TextDecoder().decode(settingsFile.contents));
  const sources = snapshot.filter(file => file.path.startsWith("app/"));
  const source = {
    ...sourceFilesFrom(sources.map(file => [file.path.slice(4), file.contents]), settings.sourceEncodings),
    directories: settings.directories ?? [],
  };
  const buildsStandard = process.argv.includes("--standard");
  const { entries } = await buildLocal(process.cwd(), {
    managed: true, settings, source, ...(buildsStandard ? { recipe: "standard" } : {}),
  });
  await writeFile("/tmp/artifacts.tar", createTar(entries));
}
