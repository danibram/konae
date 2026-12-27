import { withScratchDirectory } from "./build-scratch";
import { ignoreMissingFile } from "./optional-file";
import { spawn } from "node:child_process";
import { constants, type Dirent } from "node:fs";
import { cp, lstat, mkdir, mkdtemp, readdir, readlink, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { functionsForBuild } from "../src/kernel/functions";
import { DATA_FOLDER, DIST_FOLDER, generatedBuilderFiles, SERVER_FOLDER, SETTINGS_FILE, SOURCES_FOLDER, type AppSettings } from "../src/lib/app-folder";
import { sdkRequired } from "../src/lib/module-use";
import { renderFunctionClientRuntime } from "../src/lib/function-client";
import { textFiles } from "../src/lib/source-files";
import { checkSourceFiles, skippedName } from "../src/lib/source-rules";
import { appEntry, assembleStaticArtifact, entryNeverRunsMessage } from "../src/lib/static-artifact.js";
import { buildStandardPages, bundleFunctions } from "../src/lib/local-builder.js";
import { checkAppTypes, formatAppTypeDiagnostics, needsTypeCheck } from "../src/lib/typecheck-app.mjs";
import { actionsModuleBody } from "../src/sdk/functions";
import { commitBuildGeneration, commitLegacyBuild, withBuildGeneration, type BuildProvenance } from "./build-generation";
import { collectBuildOutputs, collectBuildPages, finishRecipeServer } from "./build-outputs";
import { readSourceTree } from "./source-tree";
import { readJson, resolveBuildRecipe } from "./build-recipe";
import { folderBuildCandidate, rebuildBeforeReuse } from "./folder-build-candidate";
import {
  buildDirectoryExists, buildPageEntries, buildServerEntries, prepareBuildTypes,
  stageBuildSources, writeBuildEntries, writeBuildTypes, type StandardTools } from "./standard-build";

export type LocalBuildOptions = {
  development?: boolean;
  settings?: AppSettings;
  managed?: boolean;
  source?: Awaited<ReturnType<typeof readSourceTree>>;
} & (| { recipe: "standard"; customBuild?: never } | { recipe?: never; customBuild?: boolean });

type BuildHost = {
  resources(): Promise<Parameters<typeof generatedBuilderFiles>[0]>;
  typeScriptLibs?: Record<string, string>;
  tools?: Partial<StandardTools>;
};

const defaultTools = { buildStandardPages, bundleFunctions, appEntry, assembleStaticArtifact, checkAppTypes, formatAppTypeDiagnostics, needsTypeCheck };

/** Puts Bun on the recipe's PATH. The compiled CLI contains it, so a computer needs no other copy. */
async function runRecipe(root: string, development: boolean | undefined) {
  await withScratchDirectory(mkdtemp(path.join(tmpdir(), "konae-bun-")), async (bin) => {
    const executable = process.execPath.replaceAll("'", "'\\''");
    await writeFile(path.join(bin, "bun"), `#!/bin/sh\nBUN_BE_BUN=1 exec '${executable}' "$@"\n`, { mode: 0o755 });
    const env = {
      ...process.env, KONAE_PRIVATE_BUILD_OUTPUT: "1", PATH: [bin, process.env.PATH].filter(Boolean).join(path.delimiter),
    };
    await new Promise<void>((resolve, reject) => {
      const child = spawn("npm", ["run", "build", ...(development ? ["--", "--dev"] : [])], { cwd: root, stdio: "inherit", env });
      child.once("error", reject);
      child.once("close", (code, signal) => {
        if (code === 0) resolve();
        else reject(Error(`npm run build failed (${signal ?? code}).`));
      });
    });
  });
}

async function generatedHelpers(root: string, authored: Set<string>, host: BuildHost) {
  const entries = generatedBuilderFiles(await host.resources());
  await writeBuildEntries(root, entries.filter(({ path }) => !authored.has(path)));
}

const linkedLegacyPaths = new Set([".git", ".konae", DATA_FOLDER]);
const stagedLegacyPaths = new Set([
  SOURCES_FOLDER, SETTINGS_FILE, DIST_FOLDER, SERVER_FOLDER, "node_modules",...linkedLegacyPaths]);
async function stageLegacyLink(root: string, work: string, source: string, target: string) {
  const link = path.resolve(path.dirname(source), await readlink(source));
  const relative = path.relative(root, link);
  const local = !path.isAbsolute(relative) && relative !== ".." && !relative.startsWith(`..${path.sep}`);
  await symlink(local ? path.join(work, relative) : link, target);
}

async function stageLegacyEntry(root: string, work: string, relative: string, entry: Dirent) {
  const source = path.join(root, relative);
  const target = path.join(work, relative);
  if (entry.isSymbolicLink()) {
    await stageLegacyLink(root, work, source, target);
  } else if (entry.isDirectory()) {
    if (entry.name === "node_modules") {
      await stageLegacyModules(root, work, relative);
      return;
    }
    await mkdir(target);
    for (const child of await readdir(source, { withFileTypes: true })) {
      await stageLegacyEntry(root, work, path.join(relative, child.name), child);
    }
  } else if (entry.isFile()) {
    await cp(source, target, { mode: constants.COPYFILE_FICLONE });
  }
}

async function stageLegacyModules(root: string, work: string, folder: string, packages = true) {
  const source = path.join(root, folder);
  const target = path.join(work, folder);
  if (!await buildDirectoryExists(source)) return;
  await rm(target, { force: true });
  await mkdir(target);
  for (const entry of await readdir(source, { withFileTypes: true })) {
    const from = path.join(source, entry.name);
    const to = path.join(target, entry.name);
    if (packages && entry.isDirectory() && (entry.name.startsWith("@") || entry.name === ".bin")) {
      await stageLegacyModules(root, work, path.join(folder, entry.name), false);
    } else if (entry.isSymbolicLink()) {
      await stageLegacyLink(root, work, from, to);
    } else {
      await symlink(from, to, entry.isDirectory() ? "dir" : "file");
    }
  }
}

async function stageLegacyAppExtras(root: string, work: string, folder = SOURCES_FOLDER) {
  for (const entry of await readdir(path.join(root, folder), { withFileTypes: true })) {
    const relative = path.join(folder, entry.name);
    if (entry.name === "node_modules" || entry.isSymbolicLink() || skippedName(entry.name)) {
      await stageLegacyEntry(root, work, relative, entry);
    } else if (entry.isDirectory()) {
      await stageLegacyAppExtras(root, work, relative);
    }
  }
}

async function stageLegacyRoot(root: string, work: string) {
  for (const entry of await readdir(root, { withFileTypes: true })) {
    const source = path.join(root, entry.name);
    const target = path.join(work, entry.name);
    if (linkedLegacyPaths.has(entry.name)) {
      await symlink(source, target, entry.isDirectory() ? "dir" : "file");
    } else if (!stagedLegacyPaths.has(entry.name)) {
      await stageLegacyEntry(root, work, entry.name, entry);
    }
  }
}

async function scratchForLegacyDev(root: string) {
  try {
    return await mkdtemp(path.join(path.dirname(root), ".konae-legacy-dev-"));
  } catch (error) {
    if (!(error instanceof Error && "code" in error && ["EACCES", "EPERM", "EROFS"].includes(String(error.code)))) throw error;
    const privateRoot = path.join(root, ".konae");
    await mkdir(privateRoot, { recursive: true, mode: 0o700 });
    return mkdtemp(path.join(privateRoot, "legacy-dev-"));
  }
}

export async function buildLocal(root: string, options: LocalBuildOptions, host: BuildHost) {
  const tools = { ...defaultTools, ...host.tools };
  const settingsFile = path.join(root, SETTINGS_FILE);
  const settings = options.settings ?? await readJson<AppSettings>(settingsFile);
  const app = path.join(root, "app");
  const source = options.source ?? await readSourceTree(app, settings?.sourceEncodings);
  checkSourceFiles(source);
  const files = textFiles(source);
  const paths = Object.keys(source.files);
  const recipe = await resolveBuildRecipe(root, source, {
    standard: options.recipe === "standard", snapshot: options.managed === true, allowLegacy: !options.managed });
  const { kind, producers, projection: project } = recipe;
  const declared = kind === "declared";
  const legacyDev = kind === "legacy" && options.development;
  const authored = new Set(project.map(entry => entry.path));
  const usesScript = producers.pages === "recipe";
  const provenance: BuildProvenance | undefined = options.managed ? undefined : {
    candidateDigest: (await folderBuildCandidate(root, source, settings)).candidateDigest,
    mode: options.development ? "development" : "production" };
  const released = settings?.released;
  if (!options.managed && (kind === "legacy" || (declared && options.customBuild !== false && recipe.nativeInstall))
      && !await buildDirectoryExists(path.join(root, "node_modules"))) {
    if (declared) {
      await writeBuildEntries(root, project);
      throw Error("Run `npm ci` in the app folder to install the custom build dependencies, then run `konae build`.");
    }
    throw Error("Install the root package dependencies, or list the custom script, package.json and package-lock.json in app/build.json and keep those files under app/build/. Then run `konae build` before publishing.");
  }
  const { functions, context } = functionsForBuild(files, settings?.modules);
  const sdk = Object.values(functions?.functions ?? {}).some(fn => fn.client)
    || sdkRequired(context.modules, files, settings?.visibility ?? "private");
  if (usesScript) {
    const neverRuns = entryNeverRunsMessage(paths, files, sdk);
    if (neverRuns) throw Error(neverRuns);
  }
  const read = async (target: string, appSource = source, appSettings = settings) => ({
    ...await collectBuildOutputs(target, appSource, appSettings),
    source: appSource, files: textFiles(appSource), settings: appSettings });

  if (usesScript && options.customBuild === false) {
    const prepared = await withBuildGeneration(root, "production", async (generation, hasProjection) => {
      if (generation) {
        if (kind === "legacy" || generation.provenance?.candidateDigest !== provenance?.candidateDigest) throw Error(rebuildBeforeReuse);
        return read(generation.directory);
      }
      if (hasProjection || (declared && recipe.version === 2)) throw Error(rebuildBeforeReuse);
      if (!functions || !Object.keys(functions.functions).length) return read(root);
      return collectBuildPages(root, source);
    });
    if ("source" in prepared) return prepared;
    return withScratchDirectory(mkdtemp(path.join(tmpdir(), "konae-prepared-build-")), async (scratch) => {
      await stageBuildSources(root, scratch, source, settings);
      const { tsconfig } = await prepareBuildTypes(scratch, source, functions, tools, host.typeScriptLibs, root);
      await writeBuildEntries(scratch, prepared.entries);
      await buildServer(scratch, scratch, undefined, tsconfig);
      return await read(scratch);
    });
  }

  async function buildServer(work: string, output: string, onExternalInput?: () => void, tsconfig?: string, manifest = functions) {
    await writeBuildEntries(output, await buildServerEntries({
      root: work, functions: manifest, development: options.development, actionsModuleSource: actionsModuleBody(), tools, onExternalInput, tsconfig,
    }));
  }

  async function execute(work: string, output: string, folder?: string) {
    let externalInputs = false;
    let appSource = source;
    let appSettings = settings;
    let manifest = functions;
    const onExternalInput = folder ? () => { externalInputs = true; } : undefined;
    const checksTypes = producers.types === "konae";
    let { configDigest, tsconfig } = checksTypes && !legacyDev
      ? await prepareBuildTypes(work, source, functions, tools, host.typeScriptLibs, folder) : {};
    if (checksTypes && legacyDev) await writeBuildTypes(work, files, manifest);
    if (producers.pages === "konae") {
      const entries = await buildPageEntries({
        root: work, assetsRoot: root, deferAssets: options.managed || options.customBuild === false, source, development: options.development,
        runtime: sdk ? renderFunctionClientRuntime((await host.resources()).runtime, functions) : "", sdk,
        routing: settings?.manifest?.routing, tools, onExternalInput, tsconfig });
      await writeBuildEntries(output, entries);
    } else {
      await runRecipe(work, options.development);
      if (legacyDev) {
        appSettings = await readJson<AppSettings>(path.join(work, SETTINGS_FILE));
        if (appSettings?.id !== settings?.id) throw Error("The legacy build changed the app ID in konae.json.");
        appSource = await readSourceTree(path.join(work, SOURCES_FOLDER), appSettings?.sourceEncodings);
        checkSourceFiles(appSource);
        manifest = functionsForBuild(textFiles(appSource), appSettings?.modules).functions;
        if (checksTypes) {
          ({ configDigest, tsconfig } = await prepareBuildTypes(work, appSource, manifest, tools, host.typeScriptLibs, folder));
        }
      }
    }
    if (producers.server === "recipe") {
      if (producers.types === "konae") await finishRecipeServer(output, manifest);
    } else {
      const recipeServer = await lstat(path.join(output, "server")).catch(ignoreMissingFile);
      if (recipeServer && declared) {
        throw Error('Build recipe v1 wrote server/. Use version 2 with "server": "recipe" to provide Function bundles.');
      }
      if (recipeServer) await rm(path.join(output, "server"), { recursive: true, force: true });
      await buildServer(work, output, onExternalInput, tsconfig, manifest);
    }
    return { result: await read(output, appSource, appSettings), configDigest, externalInputs };
  }

  if (options.managed) {
    if (declared) await generatedHelpers(root, authored, host);
    return (await execute(root, root)).result;
  }

  if (kind === "generated") await generatedHelpers(root, authored, host);
  if (kind === "legacy" && !legacyDev) {
    return commitLegacyBuild(root, async () => (await execute(root, root)).result, provenance && {
...provenance, externalInputs: true }, released);
  }
  const legacy = kind === "legacy";
  return withScratchDirectory(legacy ? scratchForLegacyDev(root) : mkdtemp(path.join(tmpdir(), "konae-native-build-")), async (scratch) => {
    await stageBuildSources(root, scratch, source, settings);
    if (legacy) {
      await stageLegacyRoot(root, scratch);
      await stageLegacyAppExtras(root, scratch);
      await stageLegacyModules(root, scratch, "node_modules");
    }
    if (declared) {
      await writeBuildEntries(scratch, project);
      await generatedHelpers(scratch, authored, host);
    }
    const { result, configDigest, externalInputs } = await execute(scratch, scratch, declared || legacy ? undefined : root);
    if (!declared) await writeBuildTypes(root, files, functions);
    await commitBuildGeneration(root, result.entries, provenance && {
      ...provenance, ...(configDigest ? { configDigest } : {}),
...(externalInputs || legacy ? { externalInputs: true } : {}) }, released);
    return result;
  });
}
