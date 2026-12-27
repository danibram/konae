import { withScratchDirectory } from "./build-scratch";
import { ignoreMissingFile } from "./optional-file";
import { lstatSync } from "node:fs";
import { mkdir, mkdtemp, readFile, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { functionsForBuild, serverFolderEntries, validateFunctions, type FunctionsManifest } from "../src/kernel/functions";
import { generateActionContract } from "../src/lib/action-contract";
import { ACTION_TYPES_FILE, renderActionTypes, renderFunctionContextTypes } from "../src/lib/action-types";
import { FUNCTION_CLIENT_TYPES_FILE, renderFunctionClientRuntime, renderFunctionClientTypes } from "../src/lib/function-client";
import type { AppSettings, FolderEntry } from "../src/lib/app-folder";
import type { buildStandardPages, bundleFunctions } from "../src/lib/local-builder.js";
import { sdkRequired } from "../src/lib/module-use";
import { sourceContents, folderFileEntries, textFiles } from "../src/lib/source-files";
import { checkSourceFiles } from "../src/lib/source-rules";
import type { appEntry, assembleStaticArtifact } from "../src/lib/static-artifact.js";
import type { checkAppTypes, formatAppTypeDiagnostics, needsTypeCheck } from "../src/lib/typecheck-app.mjs";
import { commitBuildGeneration } from "./build-generation";
import { folderBuildCandidate } from "./folder-build-candidate";
import { settingsDigest } from "./settings-digest";
import { createSourceDirectories, readSourceTree, type SourceTree } from "./source-tree";
import { effectiveBundleConfig, readNativeTypeConfig } from "./standard-type-config.mjs";
import { appTypeConfigPath, checkPortableTypeConfig } from "./portable-type-config";

export type StandardTools = {
  buildStandardPages: typeof buildStandardPages;
  bundleFunctions: typeof bundleFunctions;
  appEntry: typeof appEntry;
  assembleStaticArtifact: typeof assembleStaticArtifact;
  checkAppTypes: typeof checkAppTypes;
  formatAppTypeDiagnostics: typeof formatAppTypeDiagnostics;
  needsTypeCheck: typeof needsTypeCheck;
  loadTypeScript?: () => typeof import("typescript");
  checkGuestTypes?: (work: string, entries: string[]) => Promise<void>;
};

export async function buildDirectoryExists(directory: string) {
  return (await stat(directory).catch(ignoreMissingFile))?.isDirectory() ?? false;
}

export async function stageBuildSources(root: string, work: string, source: SourceTree, settings: AppSettings | undefined) {
  await createSourceDirectories(work, source.directories);
  await writeBuildEntries(work, [
...folderFileEntries(source),...(settings ? [{ path: "konae.json", contents: JSON.stringify(settings) }] : [])]);
  for (const relative of ["node_modules", "app/node_modules"]) {
    const installed = path.resolve(root, relative);
    if (await buildDirectoryExists(installed)) {
      await mkdir(path.dirname(path.join(work, relative)), { recursive: true });
      await symlink(installed, path.join(work, relative), "dir");
    }
  }
}

export async function writeBuildEntries(root: string, entries: FolderEntry[]) {
  for (const entry of entries) {
    const file = path.join(root, entry.path);
    await mkdir(path.dirname(file), { recursive: true });
    const bytes = typeof entry.contents === "string" ? Buffer.from(entry.contents, "utf8") : Buffer.from(entry.contents);
    if (!await readFile(file).then(current => current.equals(bytes), () => false)) await writeFile(file, bytes);
  }
}

export async function writeBuildTypes(root: string, files: Record<string, string>, functions?: FunctionsManifest) {
  const { contract } = generateActionContract({
    actionsSource: files["actions.json"] ?? '{"version":1,"actions":{}}',
    schemaSource: files["schema.sql"] ?? "" });
  await writeBuildEntries(root, [
    { path: ACTION_TYPES_FILE, contents: renderActionTypes(contract) },
...(functions ? [ { path: "functions.d.ts", contents: renderFunctionContextTypes(contract, functions) }] : [])]);
  if (!functions) await rm(path.join(root, "functions.d.ts"), { force: true });
  await writeFunctionClientTypes(root, functions);
}

async function writeFunctionClientTypes(root: string, functions: FunctionsManifest | undefined) {
  if (functions) {
    await writeBuildEntries(root, [{ path: FUNCTION_CLIENT_TYPES_FILE, contents: renderFunctionClientTypes(functions) }]);
  } else {
    await rm(path.join(root, FUNCTION_CLIENT_TYPES_FILE), { force: true });
  }
}

export async function prepareBuildTypes(work: string, source: SourceTree, functions: FunctionsManifest | undefined, tools: StandardTools, libs?: Record<string, string>, folder?: string, pagesOnly = false) {
  const loadCompiler = async () => tools.loadTypeScript ? tools.loadTypeScript() : (await import("typescript")).default;
  const portable = Object.hasOwn(source.files, appTypeConfigPath);
  const guestCheck = !folder && tools.checkGuestTypes;
  const ts = portable && !guestCheck ? await loadCompiler() : undefined;
  if (ts) checkPortableTypeConfig(ts, source);
  const tsconfig = portable ? path.join(work, "app", appTypeConfigPath) : undefined;
  if (pagesOnly) return { tsconfig };
  await writeBuildTypes(work, textFiles(source), functions);
  const paths = Object.keys(source.files);
  const entries = Object.values(functions?.functions ?? {}).map(({ entry }) => entry);
  const checkTypes = portable || tools.needsTypeCheck(paths, entries);
  if (checkTypes && guestCheck) {
    await guestCheck(work, entries);
    return { tsconfig };
  }
  if (!checkTypes) {
    if (!folder) return {};
    const configFile = path.join(folder, "tsconfig.json");
    const config = await readFile(configFile).catch(ignoreMissingFile);
    if (!config) return { configDigest: typeConfigDigest(folder, new Map([[configFile, undefined]])) };
  }
  const compiler = ts ?? await loadCompiler();
  const root = !portable && folder ? folder : work;
  const staged = !portable && folder ? readNativeTypeConfig(compiler, root, work) : undefined;
  if (checkTypes) {
    const diagnostics = tools.checkAppTypes(compiler, root, entries, libs, tsconfig ? { configPath: tsconfig } : staged);
    if (diagnostics.length) throw Error(`The type check failed.\n${tools.formatAppTypeDiagnostics(compiler, root, diagnostics)}`);
  }
  if (staged?.parsed) await writeFile(path.join(work, "tsconfig.json"), effectiveBundleConfig(compiler, staged.parsed, root, work));
  return { tsconfig, configDigest: staged ? typeConfigDigest(root, staged.files) : undefined };
}

export function typeConfigDigest(root: string, files: Map<string, string | undefined>) {
  return settingsDigest(Object.fromEntries([...files].map(([file, content]) => [path.relative(root, file), content])));
}

export async function buildPageEntries(options: {
  root: string; assetsRoot: string; deferAssets?: boolean; source: SourceTree; sdk: boolean; runtime: string;
  development?: boolean; routing?: AppSettings["manifest"]["routing"]; tools: StandardTools; onExternalInput?: () => void; tsconfig?: string;
}) {
  const { root, source, sdk, routing, runtime, development, tools, onExternalInput, tsconfig } = options;
  const assets = path.join(options.assetsRoot, "assets");
  const hasAsset = (key: string) => {
    if (options.deferAssets && !lstatSync(assets, { throwIfNoEntry: false })) return true;
    return lstatSync(path.join(assets, key), { throwIfNoEntry: false })?.isFile() ?? false;
  };
  const artifact = await tools.buildStandardPages({
    app: path.join(root, "app"), paths: Object.keys(source.files), read: async (file: string) => sourceContents(source, file),
    development, runtime, sdk, routing, warn: (message: string) => console.warn(`Warning: ${message}`),
    assembleStaticArtifact: input => tools.assembleStaticArtifact({ ...input, hasAsset }), appEntry: tools.appEntry, onExternalInput, tsconfig });
  return folderFileEntries(artifact, "dist", contents => Buffer.from(contents, "base64"));
}

export async function buildServerEntries(options: {
  root: string; functions?: FunctionsManifest; development?: boolean; actionsModuleSource: string; tools: StandardTools; onExternalInput?: () => void; tsconfig?: string;
}) {
  const { root, functions, development, actionsModuleSource, tools, onExternalInput, tsconfig } = options;
  if (!functions || !Object.keys(functions.functions).length) return [];
  return serverFolderEntries(await tools.bundleFunctions(path.join(root, "app"), functions, null, development, actionsModuleSource, onExternalInput, tsconfig));
}

export async function runGeneratedBuild(root: string, options: {
  development: boolean; pagesOnly: boolean; privateOutput: boolean; actionsModuleSource: string; runtime: string; tools: StandardTools;
}) {
  const { pagesOnly, privateOutput, runtime, development, actionsModuleSource, tools } = options;
  const settings: AppSettings = JSON.parse(await readFile(path.join(root, "konae.json"), "utf8"));
  const source = await readSourceTree(path.join(root, "app"), settings.sourceEncodings);
  checkSourceFiles(source);
  const files = textFiles(source);
  const { functions, context } = functionsForBuild(files, settings.modules);
  const pageRuntime = renderFunctionClientRuntime(runtime, functions);
  const sdk = pageRuntime !== runtime || sdkRequired(context.modules, files, settings.visibility);
  const direct = pagesOnly || privateOutput;
  if (direct) return build(root);
  return withScratchDirectory(mkdtemp(path.join(tmpdir(), "konae-generated-build-")), build);

  async function build(work: string) {
    if (!direct) {
      await stageBuildSources(root, work, source, settings);
      await writeFunctionClientTypes(root, functions);
    }
    const { configDigest, tsconfig } = await prepareBuildTypes(work, source, functions, tools, undefined, direct ? undefined : root, pagesOnly);
    let externalInputs = false;
    const onExternalInput = direct ? undefined : () => { externalInputs = true; };
    const entries = await buildPageEntries({
      root: work, assetsRoot: root, source, sdk, runtime: pageRuntime, development, routing: settings.manifest?.routing, tools, onExternalInput, tsconfig,
    });
    if (!pagesOnly) {
      if (functions) validateFunctions(functions, { ...context, staticPaths: entries.map(entry => entry.path.slice(5)) });
      entries.push(...await buildServerEntries({ root: work, functions, development, actionsModuleSource, tools, onExternalInput, tsconfig }));
    }
    if (direct) {
      await rm(path.join(root, "dist"), { recursive: true, force: true });
      if (!pagesOnly) await rm(path.join(root, "server"), { recursive: true, force: true });
      await writeBuildEntries(root, entries);
    } else {
      const { candidateDigest } = await folderBuildCandidate(root, source, settings);
      await writeBuildTypes(root, files, functions);
      await commitBuildGeneration(root, entries, {
        candidateDigest, mode: development ? "development" : "production", ...(configDigest ? { configDigest } : {}),
...(externalInputs ? { externalInputs: true } : {}) }, settings?.released);
    }
  }
}
