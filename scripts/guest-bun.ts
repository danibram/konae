import { realpath, readFile, rm, writeFile } from "node:fs/promises";
import { isBuiltin } from "node:module";
import path from "node:path";
import { FUNCTIONS_ABI, type FunctionsManifest } from "../src/kernel/functions";
import { buildStandardPages } from "../src/lib/local-builder.js";
import { builtinName, functionBuildPlugins, nodeCompatGlobals, pinnedPackageVersion } from "../src/lib/node-compat.js";
import type { SourceFiles } from "../src/lib/source-files";
import { appTypeScriptConfig } from "../src/lib/typecheck-app.mjs";
import { moduleRequests } from "./module-requests";
import type { TypeProject } from "./portable-type-config";
import type { StandardTools } from "./standard-build";

async function checkTypes(directory: string, entries: string[], projects?: TypeProject[], folder?: string) {
  // Bun names each file relative to the real path of its working directory.
  const work = await realpath(directory);
  const functions = entries.filter(entry => /\.(?:[cm]?ts|tsx)$/.test(entry)).map(entry => path.join(work, "app", entry));
  const created: string[] = [];
  const checks: string[] = [];
  const save = async (file: string, config: unknown) => {
    await writeFile(file, JSON.stringify(config), { flag: "wx" });
    created.push(file);
  };
  const id = crypto.randomUUID();
  try {
    if (projects) {
      const temporary = (file: string) => path.join(work, "app", file + "." + id + ".json");
      const types = ["actions.d.ts", "functions.d.ts", "function-client.d.ts"].map(name => path.join(work, name));
      const declarations = (await Promise.all(types.map(async file => await Bun.file(file).exists() ? file : undefined)))
        .filter((file): file is string => !!file);
      const shared = new Set(projects.filter(project => project.declarations).map(project => project.file));
      for (const project of projects) {
        const file = temporary(project.file);
        const relative = (target: string) => path.relative(path.dirname(file), target);
        const extra = project.file === "tsconfig.json" ? [...functions, ...declarations] : declarations;
        await save(file, {
          extends: "./" + path.basename(project.file),
          compilerOptions: project.declarations ? project.compilerOptions
            : { ...project.compilerOptions, noEmit: true, composite: false, incremental: false, emitDeclarationOnly: false },
          files: [...(project.files ?? []), ...extra.map(relative)],
          include: project.includeAll ? ["**/*"] : undefined,
          references: project.references.filter(ref => shared.has(ref)).map(ref => ({ path: relative(temporary(ref)) })),
        });
        if (!project.declarations || project.file === "tsconfig.json") checks.push(file);
      }
    } else {
      await save(path.join(work, "konae-" + id + ".json"), {
        ...appTypeScriptConfig,
        compilerOptions: { strict: false, types: ["*"], typeRoots: typeRoots(work, folder), noUncheckedSideEffectImports: false, ...appTypeScriptConfig.compilerOptions },
        files: functions.length ? functions : undefined,
      });
      checks.push(created[0]);
    }
    let failures = "";
    // Checks that share a referenced project write the same declarations, so they run in turn.
    for (const config of checks) failures += await runCheck(work, config, !!projects);
    if (failures) throw Error("The type check failed.\n" + failures.replaceAll("." + id + ".json", ""));
  } finally {
    await Promise.all(created.map(file => rm(file, { force: true })));
  }
}

/** The installed packages, and in `dev` also those of a workspace above the app folder. */
function typeRoots(work: string, folder?: string) {
  const roots = ["node_modules/@types", "app/node_modules/@types"].map(directory => path.join(work, directory));
  for (let parent = folder && path.dirname(folder); parent && parent !== path.dirname(parent); parent = path.dirname(parent)) {
    roots.push(path.join(parent, "node_modules/@types"));
  }
  return roots;
}

async function runCheck(work: string, config: string, references: boolean) {
  const check = Bun.spawn([process.execPath, "check", "--no-script", "--no-pretty", "--force", ...(references ? ["--build"] : []), "-p", config], {
    cwd: work, stdin: "ignore", stdout: "pipe", stderr: "pipe", env: { ...process.env, BUN_BE_BUN: "1" },
  });
  const [code, out, err] = await Promise.all([
    check.exited, new Response(check.stdout).text(), new Response(check.stderr).text(),
  ]);
  return code === 0 ? "" : out + err;
}

const globals = {
  Buffer: "__konaeBuffer", process: "__konaeProcess", global: "globalThis",
  "process.env.NODE_ENV": "__konaeNodeEnv", "global.process.env.NODE_ENV": "__konaeNodeEnv",
};

type AppTree = Awaited<ReturnType<typeof appTree>>;

/** With linkedPackages, a file outside the app belongs to a package. `npm link`, workspaces and staged builds put packages there. */
async function appTree(directory: string, linkedPackages: boolean) {
  const app = await realpath(directory);
  const holds = (file: string) => (path.resolve(file) + path.sep).startsWith(app + path.sep);
  return {
    app, holds,
    parents(folder: string) {
      const folders: string[] = [];
      for (let next = path.resolve(folder); linkedPackages || holds(next); next = path.dirname(next)) {
        folders.push(next);
        if (next === path.dirname(next)) break;
      }
      return folders;
    },
    /** Returns a path that starts with ../ for a file that the app may not read. */
    relative(file: string) {
      const target = path.resolve(file);
      if (!linkedPackages || holds(target)) return path.relative(app, target);
      const installed = target.lastIndexOf("/node_modules/");
      return installed < 0 ? "node_modules" + target : target.slice(installed + 1);
    },
  };
}

function sourcePlugin(tree: AppTree, server: boolean): Bun.BunPlugin {
  return {
    name: "konae-sources",
    setup(build) {
      build.onLoad({ filter: /.*/ }, async ({ path: file, loader }) => {
        const relative = tree.relative(file);
        if (relative.startsWith("../")) throw Error(server
          ? "Server functions can import source files only from app/." : "Browser entries can import source files only from app/.");
        if (!server && relative.startsWith("functions/")) throw Error("Server function sources cannot be imported by a browser entry.");
        if (!server || !/\.[cm]?[jt]sx?$/.test(file)) return;
        const code = await readFile(file, "utf8");
        if (!/\b(?:require|import|Buffer|process)\b/.test(code)) return;
        const requests = moduleRequests(code);
        if (requests?.computed) throw Error("Server functions require a literal module name for import() and require().");
        // An import statement would turn a CommonJS file into ESM and leave its top-level `this` undefined.
        const commonJs = requests && !requests.esm && !requests.localRequire;
        let prefix = "";
        if (/\bBuffer\b/.test(code)) prefix += commonJs
          ? `var __konaeBuffer = require("${nodeCompatGlobals()}").Buffer;\n` : 'import { Buffer as __konaeBuffer } from "node:buffer";\n';
        if (/\bprocess\b/.test(code)) {
          prefix += commonJs ? `var __konaeProcess = require("${nodeCompatGlobals()}").process;\n` : 'import __konaeProcess from "node:process";\n';
          prefix += relative.startsWith("node_modules/")
            ? 'var __konaeNodeEnv = "production";\n'
            : "var __konaeNodeEnv = __konaeProcess.env.NODE_ENV;\n";
        }
        if (prefix) return { contents: prefix + code.replace(/^#![^\n]*/, ""), loader };
      });
    },
  };
}

async function packageFile(directory: string, tree: AppTree): Promise<string | undefined> {
  for (const folder of tree.parents(directory)) {
    const file = path.join(folder, "package.json");
    if (await Bun.file(file).exists()) return file;
  }
}

/** Returns undefined when no condition matches, and null when the package refuses the path. */
function exportTarget(target: unknown, conditions: Set<string>): string | null | undefined {
  if (typeof target === "string" || target === null) return target;
  if (!target || typeof target !== "object") return undefined;
  for (const [condition, value] of Object.entries(target)) {
    const found = conditions.has(condition) || Array.isArray(target) ? exportTarget(value, conditions) : undefined;
    if (found || found === null && !Array.isArray(target)) return found;
  }
}

function exportEntry(entries: Record<string, unknown>, subpath: string): [target: unknown, match: string] {
  if (Object.hasOwn(entries, subpath)) return [entries[subpath], ""];
  const patterns = Object.keys(entries).filter(key => key.includes("*"))
    .sort((a, b) => b.indexOf("*") - a.indexOf("*") || b.length - a.length);
  for (const key of patterns) {
    const [start, end] = key.split("*");
    if (subpath.length >= key.length && subpath.startsWith(start) && subpath.endsWith(end)) {
      return [entries[key], subpath.slice(start.length, subpath.length - end.length)];
    }
  }
  return [undefined, ""];
}

/** Finds the browser build of an installed package. Bun.resolveSync alone finds the one for a server. */
async function installedPackage(request: string, directory: string, tree: AppTree, kind: string): Promise<string | undefined> {
  const [name, ...rest] = request.split("/");
  const subpath = [".", ...rest].join("/");
  for (const folder of tree.parents(directory)) {
    const root = path.join(folder, "node_modules", name);
    const manifest = Bun.file(path.join(root, "package.json"));
    if (!await manifest.exists()) continue;
    const { browser, exports } = await manifest.json();
    if (exports) {
      const conditions = new Set(["browser", "module", "default", kind === "import-statement" || kind === "dynamic-import" ? "import" : "require"]);
      const listed = typeof exports === "object" && Object.keys(exports).some(key => key.startsWith("."));
      const [entry, match] = exportEntry(listed ? exports : { ".": exports }, subpath);
      const target = exportTarget(entry, conditions);
      if (!target) throw Error(`${request} is not exported by app/node_modules/${name}.`);
      return path.join(root, target.replaceAll("*", () => match));
    }
    if (typeof browser === "string" && subpath === ".") return Bun.resolveSync(path.resolve(root, browser), root);
    const file = Bun.resolveSync("./node_modules/" + request, folder);
    const mapped = browser?.["./" + path.relative(root, file)];
    return typeof mapped === "string" ? Bun.resolveSync(path.resolve(root, mapped), root) : file;
  }
}

const requestKey = (importer: string, request: string) => path.resolve(importer) + "\0" + request;

/** Prefers an installed package over Bun's module of the same name. Adds to `handled` each request that the sources can do without. */
function browserModulesPlugin(tree: AppTree, handled: Set<string>): Bun.BunPlugin {
  return {
    name: "konae-browser-modules",
    setup(build) {
      build.onResolve({ filter: /.*/ }, async ({ path: request, importer, kind }) => {
        if (kind === "entry-point-build" || builtinName(request, importer) === undefined) return;
        const directory = path.dirname(importer);
        const manifest = await packageFile(directory, tree);
        const browser = manifest && (await Bun.file(manifest).json()).browser;
        if (browser && typeof browser === "object" && Object.hasOwn(browser, request)) {
          return browser[request] === false ? { path: request, namespace: "konae-empty" } : undefined;
        }
        const installed = request.startsWith("node:") ? undefined : await installedPackage(request, directory, tree, kind);
        if (installed) return { path: installed };
        if (kind !== "import-statement" && isBuiltin(request) && moduleRequests(await readFile(importer, "utf8"))?.guarded.has(request)) {
          handled.add(requestKey(importer, request));
          return { path: request, external: true };
        }
      });
      build.onLoad({ filter: /.*/, namespace: "konae-empty" }, () => ({ contents: "module.exports = {};", loader: "js" }));
    },
  };
}

/** Bun builds a page that imports a Node module with its own copy or an empty object. A browser has neither. */
function checkBrowserModules(inputs: Bun.BuildMetafile["inputs"], tree: AppTree, handled: Set<string>) {
  for (const [file, input] of Object.entries(inputs)) {
    if (file.startsWith("node:")) continue;
    for (const dependency of input.imports) {
      const request = dependency.original ?? dependency.path;
      if (!isBuiltin(dependency.path) || handled.has(requestKey(file, request))) continue;
      const name = dependency.path.replace(/^node:/, "");
      // Bun links a package that only re-exports a Node module straight to that module.
      const from = isBuiltin(request) ? tree.relative(file) : request;
      throw Error(`${from} cannot import the Node.js module node:${name} in a page.`);
    }
  }
}

function checkPackages(inputs: Bun.BuildMetafile["inputs"], tree: AppTree, packages: Record<string, string>) {
  for (const [file, input] of Object.entries(inputs)) {
    if (file.startsWith("konae-node-compat:") || file.startsWith("konae-actions:") || tree.relative(file).startsWith("node_modules/")) continue;
    for (const dependency of input.imports) {
      const request = dependency.original ?? dependency.path;
      if (dependency.path.startsWith("konae-node-compat") || request === "konae:actions" || request.startsWith("node:")) continue;
      if (/^[a-z]+:/.test(request)) throw Error("Server functions cannot import host modules or URLs.");
      const installed = tree.relative(dependency.path).startsWith("node_modules/");
      if (!installed && (request.startsWith(".") || Object.hasOwn(inputs, dependency.path))) continue;
      const name = request.split("/").slice(0, request.startsWith("@") ? 2 : 1).join("/");
      if (!Object.hasOwn(packages, name)) throw Error(`${request} is not in app/package.json dependencies.`);
    }
  }
}

async function bundle(root: string, entries: string[], { development, tsconfig, onExternalInput, server, linkedPackages = false }: {
  linkedPackages?: boolean; development?: boolean; tsconfig?: string; onExternalInput?: () => void;
  server?: { packages: Record<string, string>; actions: string };
}) {
  const tree = await appTree(root, linkedPackages);
  const { app } = tree;
  const plugins = [sourcePlugin(tree, !!server)];
  const handled = new Set<string>();
  if (!server) plugins.push(browserModulesPlugin(tree, handled));
  if (server) plugins.push(...functionBuildPlugins(server.actions, detail => {
    throw Object.assign(Error(detail.message), { code: detail.code });
  }) as unknown as Bun.BunPlugin[]);
  const result = await Bun.build({
    root: app, entrypoints: entries.map(entry => path.join(app, entry)), tsconfig, plugins,
    target: "browser", format: "esm", minify: !development, splitting: false, env: "disable",
    define: server ? globals : { "process.env.NODE_ENV": JSON.stringify(development ? "development" : "production") },
    naming: "[dir]/[name]-[hash].[ext]", metafile: true, throw: false,
  });
  if (!result.success) throw Error(result.logs.map(log => log.message).join("\n"));
  const { inputs, outputs } = result.metafile!;
  if (server) checkPackages(inputs, tree, server.packages);
  else checkBrowserModules(inputs, tree, handled);
  if (Object.keys(inputs).some(file => !tree.holds(file))) onExternalInput?.();
  const assets = new Set(Object.values(outputs).filter(output => !output.entryPoint).flatMap(output => Object.keys(output.inputs)));
  if (!server && assets.size) throw Error("A browser module emitted a separate asset. Put the asset in public/ and refer to it by URL.");
  const files = new Map(result.outputs.map(file => [file.path, file]));
  const scripts = new Map<string, { script: string; styles: string }>();
  for (const [file, output] of Object.entries(outputs)) {
    if (!file.endsWith(".js") || !output.entryPoint) continue;
    if (server && (output.cssBundle || output.imports.length || !output.exports.includes("handle")
      || Object.keys(output.inputs).some(file => assets.has(file)))) continue;
    const styles = output.cssBundle ? await files.get(output.cssBundle)!.text() : "";
    scripts.set(path.relative(app, output.entryPoint), { script: await files.get(file)!.text(), styles });
  }
  return scripts;
}

/** Pass the folder when the build runs outside the guest, where packages can be linked from elsewhere on the computer. */
export function bunTools(source: SourceFiles, projects?: TypeProject[], folder?: string): Partial<StandardTools> {
  const linkedPackages = !!folder;
  return {
    checkTypesWithBun: (work, entries) => checkTypes(work, entries, projects, folder),
    buildStandardPages: options => buildStandardPages({
      ...options,
      compileModule: async (app: string, entry: string) => {
        const page = (await bundle(app, [entry], { ...options, linkedPackages })).get(entry);
        if (!page) throw Error("The local builder produced no JavaScript.");
        return page;
      },
    }),
    async bundleFunctions(app: string, manifest: FunctionsManifest, _contract, development,
      actions = "export function actions(context) { return context.actions; }", onExternalInput, tsconfig) {
      const packages = JSON.parse(source.files["package.json"] ?? "{}").dependencies ?? {};
      for (const [name, version] of Object.entries(packages)) pinnedPackageVersion(name, version);
      const entries = [...new Set(Object.values(manifest.functions).map(fn => fn.entry))];
      const scripts = await bundle(app, entries, { development, tsconfig, onExternalInput, linkedPackages, server: { packages, actions } });
      const bundles = Object.fromEntries(Object.entries(manifest.functions).map(([name, fn]) => {
        const output = scripts.get(fn.entry);
        if (!output) throw Object.assign(Error(`Function ${name} bundle must be a self-contained ESM module exporting handle.`), { code: "function.bundle-contract" });
        return [name, output.script];
      }));
      return { version: 1, abi: FUNCTIONS_ABI, manifest, bundles };
    },
  };
}
