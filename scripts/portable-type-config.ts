import { ignoreMissingFile } from "./optional-file";
import { readFile } from "node:fs/promises";
import path from "node:path";
import type ts from "typescript";
import { parseFunctions } from "../src/kernel/functions";
import { parseBuildProject } from "../src/lib/build-project";
import type { SourceFiles } from "../src/lib/source-files";
import { appTypeScriptConfig } from "../src/lib/typecheck-app.mjs";
import { settingsDigest } from "./settings-digest";

export const appTypeConfigPath = "tsconfig.json";
const migration = "Move the standard build TypeScript configuration to app/tsconfig.json. Keep its extends files and alias targets inside app/ and update paths relative to their configuration file.";

export async function requirePortableTypeConfig(root: string, source: SourceFiles, report: (message: string) => void = message => { throw Error(message); }) {
  if (Object.hasOwn(source.files, appTypeConfigPath)) {
    const { default: compiler } = await import("typescript");
    return checkPortableTypeConfig(compiler, source);
  }
  const recipe = parseBuildProject(source);
  if (recipe) {
    if (recipe.version === 2 || recipe.files.includes(appTypeConfigPath)) return;
    const functions = source.files["functions.json"];
    if (functions === undefined || !Object.keys(parseFunctions(functions).functions).length) return;
  }
  const contents = await readFile(path.join(root, "tsconfig.json"), "utf8").catch(ignoreMissingFile);
  if (contents === undefined) return;
  const { default: compiler } = await import("typescript");
  const { config, error } = compiler.parseConfigFileTextToJson("tsconfig.json", contents);
  if (error || !isGeneratedTypeConfig(config)) report(migration);
}

/** Earlier versions wrote the same options and included fewer files. */
function isGeneratedTypeConfig(config: { include?: unknown }) {
  const { include, ...options } = appTypeScriptConfig;
  const { include: included, ...written } = config;
  return settingsDigest(written) === settingsDigest(options)
    && Array.isArray(included) && included.includes("app/src") && included.every(file => include.includes(file));
}

export type TypeProject = {
  file: string;
  files?: string[];
  includeAll: boolean;
  /** Other projects read its declarations. Any other project is checked on its own. */
  declarations: boolean;
  references: string[];
  compilerOptions: Record<string, unknown>;
};

/** TypeScript 7 refuses these values. Bun bundles the app whichever one a project names. */
function withoutRemovedOptions(compiler: typeof ts, options: ts.CompilerOptions) {
  const { ModuleKind, ModuleResolutionKind, ScriptTarget } = compiler;
  const result: Record<string, unknown> = { downlevelIteration: null, outFile: null, tsBuildInfoFile: null };
  for (const name of ["esModuleInterop", "allowSyntheticDefaultImports", "alwaysStrict"] as const) {
    if (options[name] === false) result[name] = true;
  }
  if (options.target !== undefined && options.target < ScriptTarget.ES2015) result.target = "es2015";
  const oldModule = options.module !== undefined && [ModuleKind.None, ModuleKind.AMD, ModuleKind.UMD, ModuleKind.System].includes(options.module);
  const oldResolution = options.moduleResolution === ModuleResolutionKind.Classic || options.moduleResolution === ModuleResolutionKind.Node10;
  if (oldModule || oldResolution) Object.assign(result, { module: "esnext", moduleResolution: "bundler" });
  return result;
}

export function checkPortableTypeConfig(compiler: typeof ts, source: SourceFiles) {
  if (!Object.hasOwn(source.files, appTypeConfigPath)) return;
  const configs = new Map<string, unknown>();
  const projects = new Set([appTypeConfigPath]);
  const fileAt = (file: string, field: string, value: string, base = path.posix.dirname(file)) => {
    const target = path.posix.normalize(path.posix.join(base, value.replace(/^\$\{configDir\}(?=\/|$)/, ".")));
    if (!value || /[:\\\0]/.test(value) || path.posix.isAbsolute(value) || target === ".." || target.startsWith("../") ||
      target.split("/").some(part => part === "node_modules" || part.startsWith(".") && part !== ".")) {
      throw Error(`app/${file} ${field} must point inside app/.`);
    }
    return target;
  };
  const visit = (file: string) => {
    if (configs.has(file)) return;
    if (!Object.hasOwn(source.files, file) || source.encodings?.[file] === "base64") {
      throw Error(`Include app/${file} as a text file in the build sources.`);
    }
    const { config, error } = compiler.parseConfigFileTextToJson(file, source.files[file]);
    if (error) throw Error(`app/${file}: ${compiler.flattenDiagnosticMessageText(error.messageText, "\n")}`);
    if (!config || typeof config !== "object" || Array.isArray(config)) throw Error(`app/${file} must contain a TypeScript configuration object.`);
    configs.set(file, config);
    const options = config.compilerOptions ?? {};
    for (const field of ["baseUrl", "rootDir", "outDir", "outFile", "declarationDir", "sourceRoot", "mapRoot"]) {
      if (typeof options[field] === "string") fileAt(file, field, options[field]);
    }
    for (const [field, values] of Object.entries({
      files: config.files, include: config.include, exclude: config.exclude, rootDirs: options.rootDirs, typeRoots: options.typeRoots,
    })) {
      if (Array.isArray(values)) for (const value of values) if (typeof value === "string") fileAt(file, field, value);
    }
    for (const values of Object.values(options.paths ?? {})) {
      if (Array.isArray(values)) for (const target of values) if (typeof target === "string" && path.posix.isAbsolute(target)) {
        throw Error(`app/${file} paths must be relative to the build configuration.`);
      }
    }
    for (const value of [config.extends ?? []].flat()) {
      if (typeof value !== "string" || !/^\.\.?\//.test(value) || !value.endsWith(".json")) {
        throw Error(`app/${file} extends must name a relative .json file carried in app/.`);
      }
      visit(fileAt(file, "extends", value));
    }
    for (const reference of Array.isArray(config.references) ? config.references : []) {
      if (typeof reference?.path !== "string") continue;
      const target = fileAt(file, "references", reference.path);
      const config = target.endsWith(".json") ? target : path.posix.join(target, appTypeConfigPath);
      projects.add(config);
      visit(config);
    }
  };
  visit(appTypeConfigPath);
  const app = "/app";
  const files = new Map(Object.entries(source.files).map(([file, contents]) => [path.posix.join(app, file), contents]));
  const host: ts.ParseConfigHost = {
    useCaseSensitiveFileNames: true,
    fileExists: file => files.has(path.posix.normalize(file)),
    readFile: file => files.get(path.posix.normalize(file)), readDirectory: () => [] };
  const result: TypeProject[] = [];
  for (const file of projects) {
    const configPath = path.posix.join(app, file);
    const { options, errors, raw, projectReferences } = compiler.parseJsonConfigFileContent(configs.get(file), host, path.posix.dirname(configPath), {}, configPath);
    const error = errors.find(error => error.code !== 18003);
    if (error) throw Error(`app/${file}: TS${error.code}: ${compiler.flattenDiagnosticMessageText(error.messageText, "\n")}`);
    const base = options.baseUrl ?? (typeof options.pathsBasePath === "string" ? options.pathsBasePath : path.posix.dirname(configPath));
    const baseFolder = path.posix.relative(app, base);
    for (const targets of Object.values(options.paths ?? {})) {
      if (Array.isArray(targets)) for (const target of targets) if (typeof target === "string") {
        if (path.posix.isAbsolute(target)) fileAt(file, "paths", path.posix.relative(app, target) || ".", "");
        else fileAt(file, "paths", target, baseFolder);
      }
    }
    const compilerOptions: Record<string, unknown> = {
      strict: options.strict ?? false,
      types: options.types ?? ["*"],
      noUncheckedSideEffectImports: options.noUncheckedSideEffectImports ?? false,
      ...withoutRemovedOptions(compiler, options),
    };
    if (options.baseUrl) {
      const prefix = path.posix.relative(path.posix.dirname(configPath), base);
      const relative = (target: string) => "./" + path.posix.join(prefix, target);
      const paths = Object.fromEntries(Object.entries(options.paths ?? {}).map(([key, targets]) => [key, targets.map(relative)]));
      paths["*"] ??= [relative("*")];
      Object.assign(compilerOptions, { baseUrl: null, paths });
    }
    result.push({
      file, files: raw.files, includeAll: !raw.files && !raw.include,
      declarations: !!options.composite && !options.noEmit,
      references: (projectReferences ?? []).map(ref => path.posix.relative(app, compiler.resolveProjectReferencePath(ref))),
      compilerOptions,
    });
  }
  return result;
}
