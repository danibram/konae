import { DATA_FOLDER, DIST_FOLDER, SERVER_FOLDER, SETTINGS_FILE, SOURCES_FOLDER, generatedFiles, type AppSettings, type FolderEntry } from "./app-folder";
import { buildProjectEntries } from "./build-project";
import { byteOrder } from "./size";
import { sourceFilesFrom, type SourceFiles } from "./source-files";
import { skippedName } from "./source-rules";
import { normalizeArchivePath, readTar } from "./tar";

const dataAndAppRoots = new Set([DATA_FOLDER, DIST_FOLDER, SERVER_FOLDER, SOURCES_FOLDER]);
const emptyActions = '{"version":1,"actions":{}}';

export function folderArchiveEntries(archive: Uint8Array) {
  const entries = readTar(archive);
  if (entries.some(entry => entry.path === SETTINGS_FILE)) return entries;
  const roots = new Set(entries.filter(entry => entry.path.split("/").length === 2 && entry.path.endsWith(`/${SETTINGS_FILE}`))
    .map(entry => entry.path.slice(0, -SETTINGS_FILE.length)));
  if (!roots.size) throw new Error(`This archive has no ${SETTINGS_FILE}, so it is not an exported app folder.`);
  if (roots.size > 1) throw new Error(`Multiple app folders contain ${SETTINGS_FILE}.`);
  const [prefix] = roots;
  return entries.filter(entry => entry.path.startsWith(prefix)).map(entry => ({ ...entry, path: entry.path.slice(prefix.length) }));
}

type TemplateInput = Parameters<typeof generatedFiles>[0];
type TemplateResources = Omit<TemplateInput, "settings" | "actionsSource" | "schemaSource" | "functionsSource" | "hasFunctions">;

export function folderRecipeEntries(sources: SourceFiles, hasPublishedArtifacts: boolean) {
  try {
    return buildProjectEntries(sources);
  } catch (error) {
    if (!hasPublishedArtifacts) throw error;
    return [];
  }
}

export function exportProjectInventory(
  entries: readonly FolderEntry[],
  resources?: TemplateResources,
) {
  const files = new Map<string, FolderEntry>();
  const repeated = new Set<string>();
  const duplicate = (path: string) => new Error(`Duplicate app folder path ${JSON.stringify(path)}.`);
  for (const entry of entries) {
    const path = normalizeArchivePath(entry.path);
    if (files.has(path)) {
      if (path === SETTINGS_FILE || dataAndAppRoots.has(path.split("/", 1)[0])) throw duplicate(path);
      repeated.add(path);
    }
    files.set(path, { ...entry, path });
  }
  const settingsEntry = files.get(SETTINGS_FILE);
  if (!settingsEntry) throw new Error(`The app folder has no ${SETTINGS_FILE}.`);
  const settingsText = typeof settingsEntry.contents === "string"
    ? settingsEntry.contents
    : new TextDecoder("utf-8", { fatal: true }).decode(settingsEntry.contents);
  const settings: AppSettings = JSON.parse(settingsText);
  const appEntries = [...files.values()].filter(entry => entry.path.startsWith(`${SOURCES_FOLDER}/`)
    && !entry.path.split("/").some(skippedName)).map(({ path, contents }) => [
    path.slice(SOURCES_FOLDER.length + 1), typeof contents === "string" ? new TextEncoder().encode(contents) : contents,
  ] as const);
  const sources = sourceFilesFrom(appEntries, settings.sourceEncodings);
  const projected = folderRecipeEntries(sources, Boolean(settings.released) && files.has(`${DIST_FOLDER}/index.html`));
  const declared = new Set(projected.map(entry => entry.path));
  for (const path of repeated) {
    if (!declared.has(path)) throw duplicate(path);
  }
  for (const entry of projected) files.set(entry.path, entry);
  if (resources) {
    const generated = folderTemplates({
      ...resources, settings, actionsSource: sources.files["actions.json"] || emptyActions,
      schemaSource: sources.files["schema.sql"] ?? "", functionsSource: sources.files["functions.json"] || undefined,
      hasFunctions: files.has(`${SERVER_FOLDER}/manifest.json`),
    });
    for (const entry of generated) {
      if (!declared.has(entry.path)) files.set(entry.path, entry);
    }
  }
  const directories = settings.directories ?? [];
  if (!Array.isArray(directories)) throw new Error("konae.json directories must be an array of app directory paths.");
  for (const directory of directories) {
    if (typeof directory !== "string" || normalizeArchivePath(directory) !== directory) {
      throw new Error(`Invalid app directory ${JSON.stringify(directory)}.`);
    }
  }
  const paths = [...files.keys(), ...directories.map(directory => `${SOURCES_FOLDER}/${directory}/`)];
  for (const path of paths) {
    let slash = path.indexOf("/");
    while (slash >= 0) {
      const parent = path.slice(0, slash);
      if (files.has(parent)) throw new Error(`App folder path ${JSON.stringify(parent)} is both a file and a directory.`);
      slash = path.indexOf("/", slash + 1);
    }
  }
  return { entries: [...files.values()].sort((a, b) => byteOrder(a.path, b.path)), sources, settings };
}

function folderTemplates(input: TemplateInput) {
  try {
    return generatedFiles(input);
  } catch (error) {
    const { actions, schemaSql } = input.settings.released ?? {};
    if (typeof actions !== "string" || typeof schemaSql !== "string") throw error;
    return generatedFiles({
      ...input, actionsSource: actions || emptyActions, schemaSource: schemaSql, functionsSource: undefined,
    });
  }
}
