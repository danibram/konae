import { serverArtifactFromFolder } from "../kernel/functions";
import { checksum } from "../mcp/client";
import { sourceFilesFrom, type SourceFiles } from "./source-files";
import { exportProjectInventory, folderArchiveEntries, folderRecipeEntries } from "./export-project-inventory";
import { DATA_FOLDER, DIST_FOLDER, dataPaths, type AppSettings } from "./app-folder";
import { packageFormat, packageVersion, type PackageComponentName, type PackageContent, type PackageManifest } from "./portable-package";
import { createTar } from "./tar";

export type ImportedFolder = {
  settings: AppSettings;
  sources: SourceFiles;
  dist: Record<string, Uint8Array>;
  assets?: Record<string, Uint8Array>;
  server?: Record<string, Uint8Array>;
  data: Partial<Record<PackageComponentName, Uint8Array>>;
};

const text = new TextDecoder("utf-8", { fatal: true });

export function readAppFolder(archive: Uint8Array): ImportedFolder {
  const { entries, sources, settings } = exportProjectInventory(folderArchiveEntries(archive));
  const inside = new Map(entries.map(({ path, contents }) => [path, typeof contents === "string" ? new TextEncoder().encode(contents) : contents]));
  const under = (folder: string) => [...inside].filter(([path]) => path.startsWith(`${folder}/`)).map(([path, contents]) => [path.slice(folder.length + 1), contents] as const);
  const dist = Object.fromEntries(under(DIST_FOLDER));
  const data: ImportedFolder["data"] = {};
  for (const name of ["database", "identity", "usage"] as const) {
    const bytes = inside.get(dataPaths[name]);
    if (bytes) data[name] = bytes;
  }
  const files = new Map(under(`${DATA_FOLDER}/files`));
  const index = files.get("index.json");
  if (index) {
    const listed = JSON.parse(text.decode(index)) as { id: string }[];
    data.files = createTar([{ path: "index.json", contents: index }, ...listed.map(({ id }) => {
      const blob = files.get(`${id}.blob`);
      if (!blob) throw new Error(`${dataPaths.files}/index.json lists file ${id}, but the folder has no ${id}.blob.`);
      return { path: `${id}.blob`, contents: blob };
    })]);
  }
  return { settings, sources, dist, data, assets: Object.fromEntries(under("assets")), server: Object.fromEntries(under("server")) };
}

export function sourcesPayload(folder: ImportedFolder, project: { id: string; name: string; slug: string }, visibility: "public" | "private") {
  if (!folder.dist["index.html"]) throw new Error(`The folder has no ${DIST_FOLDER}/index.html. Build it before importing its sources.`);
  folderRecipeEntries(folder.sources, Boolean(folder.settings.released));
  const dist = sourceFilesFrom(Object.entries(folder.dist));
  const serverArtifact = serverArtifactFromFolder(folder.server ?? {});
  return {
    ...(serverArtifact ? { serverArtifact } : {}),
    ...(folder.settings.released ? { initialReleased: folder.settings.released } : {}),
    project: { ...project, ...folder.sources, directories: folder.settings.directories ?? [], manifest: { ...folder.settings.manifest, visibility } },
    visibility, artifact: { version: 1, entrypoint: "index.html",...dist } };
}

export async function dataManifest(folder: ImportedFolder, projectId: string): Promise<PackageManifest> {
  if (!folder.data.database && folder.settings.modules?.actions?.on !== false) throw new Error(`The folder has no ${dataPaths.database}, so it carries no data to import.`);
  const contents: PackageContent[] = [];
  for (const name of ["database", "identity", "files", "usage"] as const) {
    const bytes = folder.data[name];
    if (bytes) contents.push({ name, size: bytes.length, sha256: await checksum(bytes) });
  }
  return {
    format: packageFormat, version: packageVersion, packageId: crypto.randomUUID(), createdAt: Date.now(),
    deploymentId: folder.settings.id, projectId, visibility: folder.settings.visibility,
    publishedRevision: 0, contents, excluded: [],
    modules: folder.settings.modules, signInMethods: folder.settings.signInMethods,
    signupPolicy: folder.settings.signupPolicy && { ...folder.settings.signupPolicy, allowlist: folder.settings.signupPolicy.allowlist ?? [] },
...(folder.settings.released ? { released: folder.settings.released } : {}) };
}
