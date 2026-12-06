import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import path from "node:path";
import type { AppSettings, FolderEntry } from "../src/lib/app-folder";
import { releasedBuildIdentity } from "./folder-build-candidate";
import { withBuildGeneration } from "./build-generation";
import { capturePublishedBuild } from "./published-build";
import { readNativeTypeConfig } from "./standard-type-config.mjs";
import { typeConfigDigest } from "./standard-build";

export { exportDirectories } from "./source-tree";

export async function exportArtifactEntries(root: string, candidateDigest: string, settings: AppSettings) {
  const released = settings.released;
  return withBuildGeneration(root, released ? { released: releasedBuildIdentity(released) } : "production", async (generation, hasProjection) => {
    if (!generation) {
      if (!released) return undefined;
      const entries = await capturePublishedBuild(root, released, !hasProjection);
      if (entries) return entries;
      throw Error("The published artifact is missing from this folder. Export the Deployment with `konae export --with-data`.");
    }
    if (!released && (generation.provenance?.candidateDigest !== candidateDigest || generation.provenance.externalInputs)) return undefined;
    const configDigest = !released && generation.provenance?.configDigest;
    if (configDigest) {
      const { default: ts } = await import("typescript");
      if (typeConfigDigest(root, readNativeTypeConfig(ts, root).files) !== configDigest) return undefined;
    }
    const entries: FolderEntry[] = [];
    for (const { path: file, size, sha256 } of generation.inventory) {
      const contents = await readFile(path.join(generation.directory, file));
      if (contents.length !== size || createHash("sha256").update(contents).digest("hex") !== sha256) {
        throw Error(`Build inventory mismatch for ${file}.`);
      }
      entries.push({ path: file, contents });
    }
    return entries;
  });
}
