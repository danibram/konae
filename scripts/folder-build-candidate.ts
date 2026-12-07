import path from "node:path";
import { freezeCandidate } from "../src/deployments/source-digest-identity";
import { normalizeManifest } from "../src/deployments/manifest";
import type { AppSettings } from "../src/lib/app-folder";
import { sourcePathHeld } from "../src/lib/source-rules";
import { exportDirectories, type SourceTree } from "./source-tree";
import { settingsDigest } from "./settings-digest";

export async function folderBuildCandidate(root: string, source: SourceTree, settings?: AppSettings) {
  const directories = exportDirectories(settings?.directories, source);
  if (directories?.some(directory => !sourcePathHeld(directory))) throw Error("The app declares an invalid source directory.");
  const visibility = settings?.visibility ?? "private";
  const manifest = normalizeManifest({ ...settings?.manifest, visibility });
  const frozen = await freezeCandidate({
    ...source, directories: directories ?? [],
    id: settings?.id ?? "local", name: settings?.name ?? path.basename(root), slug: settings?.slug ?? "local",
    manifest, updatedAt: 0,
    ...(settings ? { initialSettings: {
      signupPolicy: settings.signupPolicy, signInMethods: settings.signInMethods, contactEmail: settings.contactEmail,
    } } : {}),
  }, { ownerId: "local", baseRevision: 0, modules: settings?.modules ?? {} });
  return { frozen, directories, manifest, candidateDigest: settingsDigest({
    candidateDigest: frozen.candidateDigest, kernel: settings?.kernel,
  }) };
}

export const releasedBuildIdentity = (released: NonNullable<AppSettings["released"]>) => settingsDigest(released);

export const rebuildBeforeReuse = "The current app sources or settings need a production build. Run `konae build` and try again.";
