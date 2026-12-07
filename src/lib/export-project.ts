import { serverFolderEntries } from "../kernel/functions";
import { hostedRuntime, type BuildArtifact } from "../runtime/artifact";
import staticArtifactSource from "./static-artifact.js?raw";
import localBuilderSource from "./local-builder.js?raw";
import typecheckAppSource from "./typecheck-app.mjs?raw";
import nodeCompatSource from "./node-compat.js?raw";
import nodeCompatProvidersSource from "./node-compat-providers.js?raw";
import { platformMcp, decodeBase64, type Transfer } from "../mcp/client";
import { createTar } from "./tar";
import type { MiniAppProject } from "./types";
import { keptEncodings, sourceContents } from "./source-files";
import { exportProjectInventory, folderArchiveEntries } from "./export-project-inventory";
import { BUILD_PROJECT_FILE } from "./build-project";
import type { PackageComponentName } from "./portable-package";
import {
  DIST_FOLDER, KERNEL_VERSION, SETTINGS_FILE, SOURCES_FOLDER, dataEntries, defaultModuleStates, settingsForFolder,
  type FolderEntry,
} from "./app-folder";

type Exported = { manifest: { contents: { name: PackageComponentName }[] }; downloads: Record<string, Transfer>; folder: Transfer; sourcesAhead: boolean };

export async function createProjectExport(
  project: MiniAppProject,
  deploymentId?: string,
  door: { mcp: Pick<typeof platformMcp, "call" | "download" | "cancel">; build: (project: MiniAppProject) => Promise<BuildArtifact> } = { mcp: platformMcp, build: buildDraft },
): Promise<{ blob: Blob; filename: string; sourcesAhead: boolean; sourcesOnly: boolean }> {
  let entries: FolderEntry[];
  let sourcesAhead = false;
  const sourcesOnly = !deploymentId && Object.hasOwn(project.files, BUILD_PROJECT_FILE);
  if (deploymentId) {
    const exported = await door.mcp.call<Exported>("project_export", { projectId: deploymentId });
    try {
      entries = folderArchiveEntries(await door.mcp.download(exported.folder));
      for (const { name } of exported.manifest.contents) entries.push(...dataEntries(name, await door.mcp.download(exported.downloads[name])));
      sourcesAhead = exported.sourcesAhead;
    } finally {
      for (const transfer of [exported.folder, ...Object.values(exported.downloads)]) await door.mcp.cancel(transfer.transferId).catch(() => {});
    }
  } else {
    const artifact = sourcesOnly ? undefined : await door.build(project);
    const { visibility, ...manifest } = project.manifest;
    const modules = defaultModuleStates(project.modules);
    if (modules?.auth && !project.modules?.auth?.signupPolicy) modules.auth.signupPolicy = { mode: visibility === "public" ? "open" : "closed", allowlist: [] };
    const settings = settingsForFolder({
      sourceEncodings: keptEncodings(project.encodings, project.files), directories: project.directories,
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
  const { parserSource, parserLicense } = await import("../kernel/parser-assets");
  const inventory = exportProjectInventory(entries, {
    runtime: hostedRuntime, staticArtifact: staticArtifactSource, localBuilder: localBuilderSource,
    typecheckApp: typecheckAppSource, nodeCompat: nodeCompatSource, nodeCompatProviders: nodeCompatProvidersSource,
    parserSource, parserLicense,
  });
  const folder = safeFilename(project.slug);
  const archive = createTar(inventory.entries.map((entry) => ({ path: `${folder}/${entry.path}`, contents: entry.contents })));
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
