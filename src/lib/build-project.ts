import { refusal } from "../kernel/refusal";
import { sourceContents, type SourceFiles } from "./source-files";
import type { FolderEntry } from "./app-folder";
import { sourcePathHeld } from "./source-rules";

export const BUILD_PROJECT_FILE = "build.json";
export const BUILD_SOURCE_PREFIX = "build/";
const MAX_BUILD_FILES = 200;
const reservedRoots = new Set(["app", "data", "dist", "server", "releases", ".konae", ".git"]);
const sensitiveName = /(?:^|[._-])(credentials?|secrets?|tokens?|sessions?)(?:[._-]|$)/i;
const sensitiveExtension = /\.(?:pem|key|p12|pfx|keystore)$/i;

export type BuildProjectManifest =
  | { version: 1; files: string[] }
  | { version: 2; files: string[]; server: "recipe" };

export function requireStandardRecipe(source: SourceFiles) {
  if (Object.hasOwn(source.files, BUILD_PROJECT_FILE)) {
    throw refusal("build.custom-recipe", "app/build.json declares a custom build. Export the draft if needed, then run `npm ci` and `konae build` in the app folder.");
  }
}

export function parseBuildDeclaration(value: string): BuildProjectManifest {
  let input: unknown;
  try { input = JSON.parse(value); } catch { throw new Error(`app/${BUILD_PROJECT_FILE} must contain valid JSON.`); }
  if (!input || typeof input !== "object" || Array.isArray(input)) throw new Error(`app/${BUILD_PROJECT_FILE} must be an object.`);
  const version = "version" in input ? input.version : undefined;
  if (version !== 1 && version !== 2) throw new Error(`app/${BUILD_PROJECT_FILE} must declare version 1 or 2.`);
  const files = "files" in input ? input.files : undefined;
  const fields = Object.keys(input).length;
  const validFields = version === 1 ? fields === 2 : fields === 3 && "server" in input && input.server === "recipe";
  if (!Array.isArray(files) || !validFields) {
    const expected = version === 1 ? "version 1 and a files array" : 'version 2, a files array and server set to "recipe"';
    throw new Error(`app/${BUILD_PROJECT_FILE} must contain only ${expected}.`);
  }
  if (files.length === 0 || files.length > MAX_BUILD_FILES) throw new Error(`app/${BUILD_PROJECT_FILE} must list 1 to ${MAX_BUILD_FILES} files.`);
  const seen = new Set<string>();
  for (const entry of files) {
    if (typeof entry !== "string") throw new Error(`app/${BUILD_PROJECT_FILE} file paths must be strings.`);
    validateBuildPath(entry);
    if (seen.has(entry)) throw new Error(`app/${BUILD_PROJECT_FILE} lists ${JSON.stringify(entry)} more than once.`);
    seen.add(entry);
  }
  return version === 1 ? { version, files: [...seen] } : { version, files: [...seen], server: "recipe" };
}

export function parseBuildProject(sources: SourceFiles): BuildProjectManifest | undefined;
export function parseBuildProject(value: string, sources: SourceFiles): BuildProjectManifest | undefined;
export function parseBuildProject(...args: [SourceFiles] | [string, SourceFiles]): BuildProjectManifest | undefined {
  const sources = args.length === 1 ? args[0] : args[1];
  if (sources.files[BUILD_PROJECT_FILE] === undefined) return undefined;
  if (sources.encodings?.[BUILD_PROJECT_FILE] === "base64") throw new Error(`app/${BUILD_PROJECT_FILE} must be UTF-8 text.`);
  const manifest = parseBuildDeclaration(args.length === 1 ? sources.files[BUILD_PROJECT_FILE] : args[0]);
  for (const file of manifest.files) {
    const source = `${BUILD_SOURCE_PREFIX}${file}`;
    if (!sourcePathHeld(source) || sources.files[source] === undefined) throw new Error(`app/${BUILD_PROJECT_FILE} names missing or invalid source app/${source}.`);
  }
  const packageFile = "package.json";
  const lockFile = "package-lock.json";
  if (!manifest.files.includes(packageFile) || !manifest.files.includes(lockFile)) throw new Error(`app/${BUILD_PROJECT_FILE} must include package.json and package-lock.json.`);
  const packageText = sources.files[`${BUILD_SOURCE_PREFIX}${packageFile}`]!;
  if (sources.encodings?.[`${BUILD_SOURCE_PREFIX}${packageFile}`] === "base64") throw new Error("The build project package.json must be UTF-8 text.");
  let packageManifest: { scripts?: { build?: unknown } };
  try { packageManifest = JSON.parse(packageText); } catch { throw new Error("The build project package.json must contain valid JSON."); }
  if (typeof packageManifest?.scripts?.build !== "string" || !packageManifest.scripts.build.trim()) throw new Error("The build project package.json must declare scripts.build.");
  const lockText = sources.files[`${BUILD_SOURCE_PREFIX}${lockFile}`]!;
  if (sources.encodings?.[`${BUILD_SOURCE_PREFIX}${lockFile}`] === "base64") throw new Error("The build project package-lock.json must be UTF-8 text.");
  try { JSON.parse(lockText); } catch { throw new Error("The build project package-lock.json must contain valid JSON."); }
  const nodeScript = /(?:^|[\s;&|])node(?:\s+--[^\s]+)*\s+([^\s;&|]+)/.exec(packageManifest.scripts.build)?.[1];
  const available = new Set(manifest.files);
  available.add("scripts/build.mjs");
  for (const file of Object.keys(sources.files)) {
    if (sourcePathHeld(file) && !file.startsWith(BUILD_SOURCE_PREFIX) && file !== BUILD_PROJECT_FILE) {
      available.add(`app/${file}`);
    }
  }
  if (nodeScript) requireRelative(packageFile, nodeScript.startsWith(".") ? nodeScript : `./${nodeScript}`, available);
  validateStaticClosure(manifest, sources, available);
  return manifest;
}

export function buildProjectEntries(sources: SourceFiles, manifest = parseBuildProject(sources)): FolderEntry[] {
  if (!manifest) return [];
  return manifest.files.map((file) => ({ path: file, contents: sourceContents(sources, `${BUILD_SOURCE_PREFIX}${file}`) }));
}

export function validateBuildPath(value: string) {
  const parts = value.split("/");
  const base = parts.at(-1) ?? "";
  if (!sourcePathHeld(value) || value.startsWith("/") || /^[a-z]:/i.test(value) || value.includes(":")
    || reservedRoots.has(parts[0]!) || value === "konae.json" || value === "build.json"
    || sensitiveName.test(base) || sensitiveExtension.test(base) || /\.env(?:\.|$)/i.test(base) || base.toLowerCase() === ".npmrc") {
    throw new Error(`app/${BUILD_PROJECT_FILE} has a forbidden or non-normalized path ${JSON.stringify(value)}.`);
  }
}

function validateStaticClosure(manifest: BuildProjectManifest, sources: SourceFiles, available: Set<string>) {
  for (const file of manifest.files) {
    if (file === "tsconfig.json") {
      if (sources.encodings?.[`${BUILD_SOURCE_PREFIX}${file}`] === "base64") throw new Error("The build project tsconfig.json must be UTF-8 text.");
      let config: { extends?: unknown };
      try { config = JSON.parse(sources.files[`${BUILD_SOURCE_PREFIX}${file}`]!); } catch { throw new Error("The build project tsconfig.json must contain valid JSON."); }
      const bases = config.extends === undefined ? [] : Array.isArray(config.extends) ? config.extends : [config.extends];
      for (const base of bases) {
        if (typeof base === "string" && base.startsWith(".")) requireRelative(file, base, available);
      }
    }
    if (!/\.(?:[cm]?js|tsx?)$/.test(file)) continue;
    const text = sources.files[`${BUILD_SOURCE_PREFIX}${file}`];
    if (text === undefined || sources.encodings?.[`${BUILD_SOURCE_PREFIX}${file}`] === "base64") continue;
    const specifiers = [...text.matchAll(/(?:\bfrom\s*|\bimport\s*\(\s*|\brequire\s*\(\s*|\bimport\s*)["'](\.{1,2}\/[^"']+)["']/g)].map((match) => match[1]!);
    for (const specifier of specifiers) requireRelative(file, specifier, available);
  }
}

function resolveRelativeImport(from: string, specifier: string) {
  const directory = from.slice(0, from.lastIndexOf("/") + 1);
  const parts: string[] = [];
  for (const part of (directory + specifier).split("/")) {
    if (part === "" || part === ".") continue;
    if (part === ".." && parts.length && parts.at(-1) !== "..") parts.pop();
    else parts.push(part);
  }
  const resolved = parts.join("/") || ".";
  return specifier.endsWith("/") ? resolved + "/" : resolved;
}

function requireRelative(from: string, specifier: string, available: Set<string>) {
  const resolved = resolveRelativeImport(from, specifier);
  const candidates = [resolved, ...[".mjs", ".cjs", ".js", ".mts", ".cts", ".ts", ".tsx", ".json"].map((extension) => `${resolved}${extension}`), ...["index.mjs", "index.cjs", "index.js", "index.ts", "index.tsx", "index.json"].map((index) => `${resolved}/${index}`)];
  const found = candidates.some((candidate) => available.has(candidate));
  if (!found) throw new Error(`Build project file ${JSON.stringify(from)} imports ${JSON.stringify(specifier)}, but the target is not in app sources or app/${BUILD_SOURCE_PREFIX}.`);
}
