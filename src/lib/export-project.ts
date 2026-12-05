import { serverFolderEntries } from "../kernel/functions";
import { hostedRuntime, type BuildArtifact } from "../runtime/artifact";
import staticArtifactSource from "./static-artifact.js?raw";
import localBuilderSource from "./local-builder.js?raw";
import typecheckAppSource from "./typecheck-app.mjs?raw";
import nodeCompatSource from "./node-compat.js?raw";
import nodeCompatProvidersSource from "./node-compat-providers.js?raw";
import { platformMcp, decodeBase64, type Transfer } from "../mcp/client";
import { createTar, readTar } from "./tar";
import type { MiniAppProject } from "./types";
import { sourceContents, sourceFilesFrom } from "./source-files";
import { BUILD_PROJECT_FILE, buildProjectEntries } from "./build-project";
import type { PackageComponentName } from "./portable-package";
import {
  DIST_FOLDER, KERNEL_VERSION, SETTINGS_FILE, SOURCES_FOLDER, dataEntries, defaultModuleStates, generatedFiles, settingsForFolder,
  type AppSettings, type FolderEntry,
} from "./app-folder";

type Exported = { manifest: { contents: { name: PackageComponentName }[] }; downloads: Record<string, Transfer>; folder: Transfer; sourcesAhead: boolean };

export async function createProjectExport(
  project: MiniAppProject,
  deploymentId?: string,
  door: { mcp: Pick<typeof platformMcp, "call" | "download" | "cancel">; build: (project: MiniAppProject) => Promise<BuildArtifact> } = { mcp: platformMcp, build: buildDraft },
): Promise<{ blob: Blob; filename: string; sourcesAhead: boolean; sourcesOnly: boolean }> {
  let entries: FolderEntry[];
  let settings: AppSettings;
  let sourcesAhead = false;
  const sourcesOnly = !deploymentId && Object.hasOwn(project.files, BUILD_PROJECT_FILE);
  if (deploymentId) {
    const exported = await door.mcp.call<Exported>("project_export", { projectId: deploymentId });
    try {
      entries = readTar(await door.mcp.download(exported.folder));
      for (const { name } of exported.manifest.contents) entries.push(...dataEntries(name, await door.mcp.download(exported.downloads[name])));
      sourcesAhead = exported.sourcesAhead;
    } finally {
      for (const transfer of [exported.folder, ...Object.values(exported.downloads)]) await door.mcp.cancel(transfer.transferId).catch(() => {});
    }
    settings = JSON.parse(new TextDecoder().decode(entries.find((entry) => entry.path === SETTINGS_FILE)!.contents as Uint8Array));
  } else {
    const artifact = sourcesOnly ? undefined : await door.build(project);
    const { visibility, ...manifest } = project.manifest;
    const modules = defaultModuleStates(project.modules);
    if (modules?.auth) modules.auth.signupPolicy = { mode: visibility === "public" ? "open" : "closed", allowlist: [] };
    settings = settingsForFolder({
      id: project.id, name: project.name, slug: project.slug, visibility,
      kernel: KERNEL_VERSION, modules, manifest,
    });
    entries = [
      ...artifact?.serverArtifact ? await serverFolderEntries(artifact.serverArtifact) : [],
      { path: SETTINGS_FILE, contents: `${JSON.stringify(settings, null, 2)}\n` },
      ...Object.keys(project.files).map((file) => ({ path: `${SOURCES_FOLDER}/${file}`, contents: sourceContents(project, file) })),
      ...Object.entries(artifact?.files ?? {}).map(([file, contents]) => ({
        path: `${DIST_FOLDER}/${file}`,
        contents: artifact?.encodings?.[file] === "base64" ? decodeBase64(contents) : contents,
      })),
    ];
  }
  const text = (file: string) => {
    const entry = entries.find((item) => item.path === `${SOURCES_FOLDER}/${file}`);
    return entry === undefined ? "" : typeof entry.contents === "string" ? entry.contents : new TextDecoder().decode(entry.contents);
  };
  const { parserSource, parserLicense } = await import("../kernel/parser-assets");
  const actionsSource = entries.some((item) => item.path === `${SOURCES_FOLDER}/actions.json`) ? text("actions.json") : '{"version":1,"actions":{}}';
  entries.push(...generatedFiles({ settings, actionsSource, schemaSource: text("schema.sql"), functionsSource: text("functions.json") || undefined, runtime: hostedRuntime, staticArtifact: staticArtifactSource, localBuilder: localBuilderSource, typecheckApp: typecheckAppSource, nodeCompat: nodeCompatSource, nodeCompatProviders: nodeCompatProvidersSource, parserSource, parserLicense }));
  const appSourceEntries = entries.filter((entry) => entry.path.startsWith(`${SOURCES_FOLDER}/`)).map((entry) => [
    entry.path.slice(SOURCES_FOLDER.length + 1),
    entry.contents instanceof Uint8Array ? entry.contents : new TextEncoder().encode(entry.contents),
  ] as const);
  entries.push(...buildProjectEntries(sourceFilesFrom(appSourceEntries)));
  const folder = safeFilename(project.slug);
  const archive = createTar(entries.map((entry) => ({ path: `${folder}/${entry.path}`, contents: entry.contents })));
  const bytes = new ArrayBuffer(archive.byteLength);
  new Uint8Array(bytes).set(archive);
  return { blob: new Blob([bytes], { type: "application/x-tar" }), filename: `${folder}.tar`, sourcesAhead, sourcesOnly };
}

async function buildDraft(project: MiniAppProject) {
  const { buildProjectInBrowser } = await import("../runtime/browser-build");
  return buildProjectInBrowser(project);
}

export function exportedMessage(filename: string, published: boolean, sourcesAhead: boolean, sourcesOnly = false) {
  if (sourcesOnly) return `${filename} saved with the custom build sources. Run \`npm ci\` and then \`konae build\` in the extracted folder to create dist/ before importing it.`;
  if (!published) return `${filename} saved. It holds the app's files. A draft has no accounts or rows yet.`;
  return sourcesAhead
    ? `${filename} saved. It holds the app's accounts, rows and rules, and your edits; an app started from it runs your last deploy until you deploy again.`
    : `${filename} saved. It holds the app's files, accounts, rows and rules.`;
}

function safeFilename(value: string) {
  const filename = value.toLowerCase().replace(/[^a-z0-9-]+/g, "-").replace(/^-+|-+$/g, "");
  return filename || "konae-app";
}
