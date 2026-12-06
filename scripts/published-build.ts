import { createHash } from "node:crypto";
import { lstat, readFile, readdir } from "node:fs/promises";
import path from "node:path";
import { verifyServerFolder } from "../src/kernel/functions";
import type { AppSettings } from "../src/lib/app-folder";
import { releasedBuildIdentity } from "./folder-build-candidate";
import { settingsDigest } from "./settings-digest";

export type ReleasedBuild = NonNullable<AppSettings["released"]>;

async function lstatIfPresent(file: string) {
  return lstat(file).catch((error: NodeJS.ErrnoException) => {
    if (error.code !== "ENOENT") throw error;
  });
}

async function readArtifactTrees(root: string) {
  const entries: { path: string; contents: Buffer }[] = [];
  async function visit(file: string) {
    const absolute = path.join(root, file);
    const info = await lstat(absolute);
    if (info.isFile()) entries.push({ path: file, contents: await readFile(absolute) });
    else if (info.isDirectory()) {
      for (const name of await readdir(absolute)) await visit(`${file}/${name}`);
    } else throw Error(`Expected a regular app folder file at ${file}.`);
  }
  await visit("dist");
  if (await lstatIfPresent(path.join(root, "server"))) await visit("server");
  return entries;
}

async function matchingArtifact(root: string, released: ReleasedBuild, legacy: boolean) {
  if (!(await lstatIfPresent(path.join(root, "dist/index.html")))?.isFile()) return;
  const entries = await readArtifactTrees(root);
  if (legacy && !released.artifactDigest) return entries;

  const dist = entries.filter(entry => entry.path.startsWith("dist/"))
    .sort((a, b) => Buffer.compare(Buffer.from(a.path), Buffer.from(b.path)));
  const hash = createHash("sha256");
  for (const { path: file, contents } of dist) {
    hash.update(file.slice(5)).update("\0").update(createHash("sha256").update(contents).digest("hex"));
  }
  if (hash.digest("hex") !== released.artifactDigest) return;

  const server = Object.fromEntries(entries.flatMap(({ path: file, contents }) =>
    file.startsWith("server/") ? [[file.slice(7), contents]] : []));
  await verifyServerFolder(server);
  const manifest = server["manifest.json"] && JSON.parse(server["manifest.json"].toString("utf8"));
  if (settingsDigest(manifest) !== settingsDigest(released.server)) return;
  return entries;
}

export async function capturePublishedBuild(root: string, released: ReleasedBuild, allowRaw: boolean) {
  const pulled = path.join(root, ".konae/pull");
  const file = path.join(pulled, "konae.json");
  const readPulledSettings = async () => {
    const raw = await readFile(file, "utf8").catch((error: NodeJS.ErrnoException) => {
      if (error.code !== "ENOENT") throw error;
    });
    return raw === undefined ? undefined : (JSON.parse(raw) as AppSettings).released;
  };
  const expected = releasedBuildIdentity(released);
  const pulledRelease = await readPulledSettings();
  if (pulledRelease && releasedBuildIdentity(pulledRelease) === expected) {
    const entries = await matchingArtifact(pulled, released, false).catch((error: NodeJS.ErrnoException) => {
      if (error.code !== "ENOENT") throw error;
    });
    const latest = await readPulledSettings();
    if (entries && latest && releasedBuildIdentity(latest) === expected) return entries;
  }
  if (allowRaw) return matchingArtifact(root, released, true);
}
