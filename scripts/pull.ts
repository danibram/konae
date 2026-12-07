import { cp, mkdir, mkdtemp, readFile, rename as fsRename, rm, stat, writeFile } from "node:fs/promises";
import { createHash, randomUUID } from "node:crypto";
import { tmpdir } from "node:os";
import path from "node:path";
import { McpError, type McpClient, type Transfer } from "../src/mcp/client";
import { checkPackageManifest, packageComponentFiles, type PackageComponentName, type PackageManifest } from "../src/lib/portable-package";
import { dataEntries, SETTINGS_FILE } from "../src/lib/app-folder";
import { downloadToFile, writeFolderEntries } from "./package-files";
import { verifyServerFolder } from "../src/kernel/functions";
import { readTar } from "../src/lib/tar";
import { directoriesForFiles } from "../src/lib/project-files";
import { sourcePathHeld } from "../src/lib/source-rules";
import { settingsDigest, settingsMatchAfterLocalModuleDecision } from "./settings-digest";
import { matchesSourceRevisionScope, sourceRevisionScope } from "./source-revision";
import { exportDirectories, fingerprintSourceTree, readSourceTree } from "./source-tree";

export const PULL_DIRECTORY = ".konae/pull";
const RECORD = "pull.json";

export type Pulled = { manifest: PackageManifest; from: string; at: number; snapshotId?: string; dataOnly?: boolean; sourceBaseline?: { packageId: string; sourceDigest?: string; sourcesRevision?: number; capturedAt: number }; sourcesRevision?: number; sourceDigest?: string; sourcesInstalled?: boolean };

export const NEEDS_EXPORT_DATA = "Downloading live data needs a credential with export_data. Run konae login --browser --export-data --url <installation URL> --dir <folder>, or create a token with export_data for this project.";

export async function downloadPackage(client: McpClient, deploymentId: string, directory: string, includeFolder = true) {
  let exported: { manifest: unknown; downloads: Record<string, Transfer>; folder?: Transfer };
  try {
    exported = await client.call("project_export", { projectId: deploymentId });
  } catch (error) {
    if (error instanceof Error && error.message.includes("Unknown tool")) throw Error(NEEDS_EXPORT_DATA);
    throw error;
  }
  try {
    const manifest = checkPackageManifest(exported.manifest);
    const files: { name: PackageComponentName; file: string; size: number }[] = [];
    for (const content of manifest.contents) {
      const transfer = exported.downloads[content.name];
      if (!transfer || transfer.size !== content.size || transfer.sha256 !== content.sha256) throw Error(`The ${content.name} download does not match the export's manifest.`);
      const file = path.join(directory, packageComponentFiles[content.name]);
      await downloadToFile(client, transfer, file);
      files.push({ name: content.name, file, size: content.size });
    }
    let folderFile: string | undefined;
    if (includeFolder && exported.folder) {
      folderFile = path.join(directory, "folder.tar");
      if (!Number.isSafeInteger(exported.folder.size) || exported.folder.size < 0) throw new McpError("Invalid app folder download size.");
      await downloadToFile(client, exported.folder, folderFile);
    }
    return { manifest, files, folderFile };
  } finally {
    for (const transfer of [...Object.values(exported.downloads), ...(exported.folder ? [exported.folder] : [])]) await client.cancel(transfer.transferId).catch(() => {});
  }
}

export async function downloadData(client: McpClient, deploymentId: string, folder: string) {
  const scratch = await mkdtemp(path.join(tmpdir(), "konae-data-"));
  try {
    const { manifest, files } = await downloadPackage(client, deploymentId, scratch, false);
    await writePackageData(folder, files);
    return manifest;
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
}

async function writePackageData(directory: string, files: readonly { name: PackageComponentName; file: string }[]) {
  for (const { name, file } of files) {
    await writeFolderEntries(directory, dataEntries(name, new Uint8Array(await readFile(file))));
  }
}

export async function pullLocal(root: string, client: McpClient, from: string, projectId: string, options: { rename?: typeof fsRename; dataOnly?: boolean } = {}): Promise<Pulled> {
  const rename = options.rename ?? fsRename;
  if (options.dataOnly) return pullDataOnly(root, client, from, projectId, rename);
  const remote = await client.call<{ deployment?: { id: string } | null }>("project_inspect", { projectId });
  if (!remote.deployment) throw Error("This project has no Deployment to pull from. Publish it first.");
  await mkdir(path.join(root, ".konae"), { recursive: true });
  const scratch = await mkdtemp(path.join(root, ".konae/pull-"));
  try {
    const downloaded = await downloadPackage(client, remote.deployment.id, scratch);
    const manifest = downloaded.manifest;
    if (!downloaded.folderFile) throw new Error("The export has no app folder download.");
    const sourceMetadata = await client.call<{ revision: number; project?: { id: string; name: string; slug: string; manifest: Record<string, unknown>; directories?: unknown } | null }>("project_sources_read", { projectId, metadataOnly: true });
    if (manifest.sourcesRevision != null && sourceMetadata.revision !== manifest.sourcesRevision) throw new Error("Sources changed during pull. Run konae pull again.");
    if (sourceMetadata.project && sourceMetadata.project.id !== projectId) throw new Error("The exported sources do not match this project.");
    const folderEntries = readTar(new Uint8Array(await readFile(downloaded.folderFile)));
    const settingsEntries = folderEntries.filter((entry) => entry.path === SETTINGS_FILE);
    if (settingsEntries.length !== 1) throw new Error("The export must contain one " + SETTINGS_FILE + ".");
    let remoteSettings = JSON.parse(new TextDecoder().decode(settingsEntries[0]!.contents)) as Record<string, unknown>;
    if (sourceMetadata.project) {
      const sourceManifest = { ...sourceMetadata.project.manifest };
      const visibility = sourceManifest.visibility;
      delete sourceManifest.visibility;
      delete sourceManifest.signupPolicy;
      remoteSettings.name = sourceMetadata.project.name;
      remoteSettings.slug = sourceMetadata.project.slug;
      if (visibility === "private" || visibility === "public") remoteSettings.visibility = visibility;
      remoteSettings.manifest = sourceManifest;
    }
    const remoteSettingsBytes = new TextEncoder().encode(JSON.stringify(remoteSettings, null, 2) + "\n");
    const remoteSettingsDigest = settingsDigest(remoteSettings);
    await writeFile(path.join(scratch, SETTINGS_FILE), remoteSettingsBytes);
    const sourceEntries = folderEntries
      .filter((entry) => entry.path.startsWith("app/"))
      .map((entry) => ({ path: entry.path.slice(4), contents: entry.contents }));
    const artifactEntries = folderEntries
      .filter((entry) => entry.path.startsWith("dist/"))
      .map((entry) => ({ path: entry.path.slice(5), contents: entry.contents }));
    const serverEntries = folderEntries.filter((entry) => entry.path.startsWith("server/")).map((entry) => ({ path: entry.path.slice(7), contents: entry.contents }));
    await verifyServerFolder(Object.fromEntries(serverEntries.map((entry) => [entry.path, entry.contents])));
    await writeFolderEntries(path.join(scratch, "server"), serverEntries, "server folder");
    const stagedApp = path.join(scratch, "app");
    await mkdir(stagedApp, { recursive: true });
    await writeFolderEntries(stagedApp, sourceEntries, "app folder");
    const declaredDirectories = sourceMetadata.project?.directories ?? remoteSettings.directories ?? [];
    if (!Array.isArray(declaredDirectories) || !declaredDirectories.every((directory) => typeof directory === "string" && sourcePathHeld(directory))) {
      throw Error("The exported source directories are invalid.");
    }
    for (const directory of declaredDirectories) await mkdir(path.join(stagedApp, directory), { recursive: true });
    const stagedDist = path.join(scratch, "dist");
    await mkdir(stagedDist, { recursive: true });
    await writeFolderEntries(stagedDist, artifactEntries, "dist folder");
    await writePackageData(scratch, downloaded.files);
    const incoming = await readSourceTree(stagedApp);
    const fingerprint = await fingerprintSourceTree(incoming);
    const pulled: Pulled = { manifest, from, at: Date.now(), snapshotId: randomUUID(), sourcesRevision: manifest.sourcesRevision ?? 0, sourceDigest: fingerprint.sourceDigest };
    const target = path.join(root, PULL_DIRECTORY);
    const currentApp = path.join(root, "app");
    const markerPath = path.join(root, ".konae/source-revision.json");
    let marker: { sourceDigest?: string; treeDigest?: string; settingsDigest?: string; installation?: string; projectId?: string } | undefined;
    try { marker = JSON.parse(await readFile(markerPath, "utf8")) as typeof marker; } catch { marker = undefined; }
    if (!matchesSourceRevisionScope(marker, from, projectId)) marker = undefined;
    const local = await readSourceTree(currentApp).catch(() => undefined);
    let localSettings: unknown;
    try { localSettings = JSON.parse(await readFile(path.join(root, SETTINGS_FILE), "utf8")); } catch { localSettings = undefined; }
    const localSettingsDigest = localSettings === undefined ? undefined : settingsDigest(localSettings);
    let cleanApp = false;
    if (local) {
      const current = await fingerprintSourceTree(local);
      const retainedDirectories = new Set([...directoriesForFiles(local.files), ...incoming.directories]);
      const legacyBaseline = marker?.treeDigest === undefined && current.sourceDigest === marker?.sourceDigest
        && local.directories.every((directory) => retainedDirectories.has(directory));
      cleanApp = current.treeDigest === marker?.treeDigest || current.treeDigest === fingerprint.treeDigest || legacyBaseline;
      // Older managed publications hashed explicit transport directories instead of the full tree.
      if (!cleanApp && marker?.treeDigest && marker.sourceDigest === current.sourceDigest && marker.settingsDigest === localSettingsDigest) {
        const declared = localSettings && typeof localSettings === "object" && "directories" in localSettings
          ? localSettings.directories : undefined;
        if (declared === undefined || Array.isArray(declared) && declared.every(directory => typeof directory === "string" && local.directories.includes(directory))) {
          const directories = exportDirectories(declared, local) ?? [];
          cleanApp = (await fingerprintSourceTree({ ...local, directories })).treeDigest === marker.treeDigest;
        }
      }
    }
    const localModuleDecision = settingsMatchAfterLocalModuleDecision(localSettings, remoteSettings);
    const cleanSettings = localSettingsDigest !== undefined && (localSettingsDigest === marker?.settingsDigest || localSettingsDigest === remoteSettingsDigest || localModuleDecision);
    const cleanToReplace = cleanApp && cleanSettings;
    pulled.sourcesInstalled = cleanToReplace;
    await writeFile(path.join(scratch, RECORD), JSON.stringify(pulled, null, 2), { mode: 0o600 });
    const nonce = randomUUID();
    const retiredApp = path.join(root, `.app-pull-retired-${nonce}`);
    const retiredSettings = path.join(root, `.settings-pull-retired-${nonce}`);
    const retiredPull = path.join(root, `.konae-pull-retired-${nonce}`);
    const retiredMarker = path.join(root, `.source-revision-retired-${nonce}`);
    const stagedMarker = path.join(root, `.source-revision-staged-${nonce}`);
    const stagedSettings = path.join(root, `.settings-pull-staged-${nonce}`);
    const pullSwap = { staged: scratch, target, retired: retiredPull, directory: true };
    if (cleanToReplace) {
      try {
        await writeFile(stagedMarker, JSON.stringify({ ...sourceRevisionScope(from, projectId), sourcesRevision: pulled.sourcesRevision, ...fingerprint, settingsDigest: remoteSettingsDigest }, null, 2), { mode: 0o600 });
        await writeFile(stagedSettings, remoteSettingsBytes, { mode: 0o600 });
        await installPull(rename, [
          { staged: stagedApp, target: currentApp, retired: retiredApp, directory: true },
          { staged: stagedSettings, target: path.join(root, SETTINGS_FILE), retired: retiredSettings },
          pullSwap,
          { staged: stagedMarker, target: markerPath, retired: retiredMarker },
        ]);
      } finally {
        await rm(stagedMarker, { force: true });
        await rm(stagedSettings, { force: true });
      }
    } else {
      await installPull(rename, [pullSwap]);
    }
    return pulled;
  } catch (error) {
    await rm(scratch, { recursive: true, force: true });
    throw error;
  }
}

async function pullDataOnly(root: string, client: McpClient, from: string, projectId: string, rename: typeof fsRename): Promise<Pulled> {
  const remote = await client.call<{ deployment?: { id: string } | null }>("project_inspect", { projectId });
  if (!remote.deployment) throw Error("This project has no Deployment to pull from. Publish it first.");
  await mkdir(path.join(root, ".konae"), { recursive: true });
  const scratch = await mkdtemp(path.join(root, ".konae/pull-data-"));
  try {
    const { manifest, files } = await downloadPackage(client, remote.deployment.id, scratch, false);
    await mkdir(path.join(scratch, "data"), { recursive: true });
    await writePackageData(scratch, files);
    const previous = await readPulled(root);
    const sourceBaseline = previous?.sourceBaseline ?? (previous ? {
      packageId: previous.manifest.packageId,
      sourcesRevision: previous.sourcesRevision ?? previous.manifest.sourcesRevision ?? undefined,
      sourceDigest: previous.sourceDigest,
      capturedAt: previous.at,
    } : undefined);
    const pulled: Pulled = { manifest, from, at: Date.now(), snapshotId: randomUUID(), dataOnly: true, ...(sourceBaseline ? { sourceBaseline } : {}) };
    const target = path.join(root, PULL_DIRECTORY);
    const merged = path.join(root, `.konae-pull-data-staged-${randomUUID()}`);
    const retired = path.join(root, `.konae-pull-data-retired-${randomUUID()}`);
    const record = path.join(scratch, RECORD);
    await writeFile(record, JSON.stringify(pulled, null, 2), { mode: 0o600 });
    try {
      if (await exists(target)) await cp(target, merged, { recursive: true, errorOnExist: true });
      await rm(path.join(merged, "data"), { recursive: true, force: true });
      await renameDirectory(path.join(scratch, "data"), path.join(merged, "data"));
      for (const file of Object.values(packageComponentFiles)) await rm(path.join(merged, file), { force: true });
      for (const { name, file } of files) await cp(file, path.join(merged, packageComponentFiles[name]));
      const stagedFolder = path.join(merged, "folder.tar");
      const oldBaseline = path.join(merged, "folder-baseline.tar");
      if (await exists(stagedFolder)) {
        if (!await exists(oldBaseline)) await fsRename(stagedFolder, oldBaseline);
        else await rm(stagedFolder, { force: true });
      }
      await cp(record, path.join(merged, RECORD));
      await installPull(rename, [{ staged: merged, target, retired, directory: true }]);
    } finally {
      await rm(merged, { recursive: true, force: true });
    }
    return pulled;
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
}

type PullSwap = { staged: string; target: string; retired: string; directory?: true };

async function installPull(rename: typeof fsRename, swaps: readonly PullSwap[]) {
  const undo: (() => Promise<void>)[] = [];
  try {
    for (const { staged, target, retired, directory } of swaps) {
      if (await exists(target)) {
        await rename(target, retired);
        undo.push(async () => { if (await exists(retired)) await rename(retired, target); });
      }
      await rename(staged, target);
      undo.push(() => rm(target, { recursive: directory, force: true }));
    }
  } catch (error) {
    for (const restore of undo.reverse()) await restore();
    throw error;
  }
  for (const { retired } of swaps) await rm(retired, { recursive: true, force: true });
}

async function renameDirectory(from: string, to: string) {
  await mkdir(path.dirname(to), { recursive: true });
  await fsRename(from, to);
}

async function exists(file: string) { try { await stat(file); return true; } catch { return false; } }

export async function readPulled(root: string): Promise<Pulled | undefined> {
  let text: string;
  try { text = await readFile(path.join(root, PULL_DIRECTORY, RECORD), "utf8"); }
  catch (error) { if ((error as NodeJS.ErrnoException).code === "ENOENT") return undefined; throw error; }
  const pulled = JSON.parse(text) as Pulled;
  return { ...pulled, manifest: checkPackageManifest(pulled.manifest) };
}

export async function extractVerifiedPulledData(root: string, target: string, pulled: Pulled): Promise<void> {
  const manifest = checkPackageManifest(pulled.manifest);
  await mkdir(target, { recursive: true });
  const pull = path.join(root, PULL_DIRECTORY);
  for (const component of manifest.contents) {
    const raw = path.join(pull, packageComponentFiles[component.name]);
    let bytes: Uint8Array;
    try { bytes = new Uint8Array(await readFile(raw)); }
    catch (error) {
      if ((error as NodeJS.ErrnoException).code === "ENOENT") throw Error(`The raw ${component.name} component for snapshot ${manifest.packageId} is missing. Run konae pull again.`);
      throw error;
    }
    const digest = createHash("sha256").update(bytes).digest("hex");
    if (bytes.byteLength !== component.size || digest !== component.sha256) {
      throw Error(`The raw ${component.name} component no longer matches snapshot ${manifest.packageId}. Run konae pull again.`);
    }
    await writeFolderEntries(target, dataEntries(component.name, bytes), "snapshot");
  }
}

export function describePulled(pulled: Pulled) {
  const size = (bytes: number) => bytes < 1024 * 1024 ? `${Math.max(1, Math.round(bytes / 1024))} KiB` : `${(bytes / 1024 / 1024).toFixed(1)} MiB`;
  const parts = pulled.manifest.contents.map((content) => `${content.name} ${size(content.size)}`).join(", ");
  return `that ${new URL(pulled.from).host} held at ${new Date(pulled.at).toISOString().replace(/\.\d+Z$/, "Z")} (${parts})`;
}
