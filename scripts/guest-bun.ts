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

export async function checkGuestTypes(work: string, entries: string[], projects?: TypeProject[]) {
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
        compilerOptions: { strict: false, noUncheckedSideEffectImports: false, ...appTypeScriptConfig.compilerOptions },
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

async function runCheck(work: string, config: string, references: boolean) {
  const check = Bun.spawn([process.execPath, "check", "--no-script", "--no-pretty", "--force", ...(references ? ["--build"] : []), "-p", config], {
    cwd: work, stdin: "ignore", stdout: "pipe", stderr: "pipe",
  });
  const [code, out, err] = await Promise.all([
    check.exited, new Response(check.stdout).text(), new Response(check.stderr).text(),
  ]);
  if (code === 0) return "";
  return out + err || `bun check exited with code ${code}.\n`;
}

const globals = {
  Buffer: "__konaeBuffer", process: "__konaeProcess", global: "globalThis",
  "process.env.NODE_ENV": "__konaeNodeEnv", "global.process.env.NODE_ENV": "__konaeNodeEnv",
};

function sourcePlugin(app: string, server: boolean): Bun.BunPlugin {
  return {
    name: "konae-sources",
    setup(build) {
      build.onLoad({ filter: /.*/ }, async ({ path: file, loader }) => {
        const relative = path.relative(app, file);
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

async function packageFile(directory: string, app: string): Promise<string | undefined> {
  for (; directory.startsWith(app); directory = path.dirname(directory)) {
    const file = path.join(directory, "package.json");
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
async function installedPackage(request: string, directory: string, app: string, kind: string): Promise<string | undefined> {
  const [name, ...rest] = request.split("/");
  const subpath = [".", ...rest].join("/");
  for (; directory.startsWith(app); directory = path.dirname(directory)) {
    const root = path.join(directory, "node_modules", name);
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
    const file = Bun.resolveSync("./node_modules/" + request, directory);
    const mapped = browser?.["./" + path.relative(root, file)];
    return typeof mapped === "string" ? Bun.resolveSync(path.resolve(root, mapped), root) : file;
  }
}

const requestKey = (importer: string, request: string) => path.resolve(importer) + "\0" + request;

/** Prefers an installed package over Bun's module of the same name. Adds to `handled` each request that the sources can do without. */
function browserModulesPlugin(app: string, handled: Set<string>): Bun.BunPlugin {
  return {
    name: "konae-browser-modules",
    setup(build) {
      build.onResolve({ filter: /.*/ }, async ({ path: request, importer, kind }) => {
        if (kind === "entry-point-build" || builtinName(request, importer) === undefined) return;
        const directory = path.dirname(importer);
        const manifest = await packageFile(directory, app);
        const browser = manifest && (await Bun.file(manifest).json()).browser;
        if (browser && typeof browser === "object" && Object.hasOwn(browser, request)) {
          return browser[request] === false ? { path: request, namespace: "konae-empty" } : undefined;
        }
        const installed = request.startsWith("node:") ? undefined : await installedPackage(request, directory, app, kind);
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
function checkBrowserModules(inputs: Bun.BuildMetafile["inputs"], app: string, handled: Set<string>) {
  for (const [file, input] of Object.entries(inputs)) {
    if (file.startsWith("node:")) continue;
    for (const dependency of input.imports) {
      const request = dependency.original ?? dependency.path;
      if (!isBuiltin(dependency.path) || handled.has(requestKey(file, request))) continue;
      const name = dependency.path.replace(/^node:/, "");
      // Bun links a package that only re-exports a Node module straight to that module.
      const from = isBuiltin(request) ? path.relative(app, file) : request;
      throw Error(`${from} cannot import the Node.js module node:${name} in a page.`);
    }
  }
}

function checkPackages(inputs: Bun.BuildMetafile["inputs"], app: string, packages: Record<string, string>) {
  for (const [file, input] of Object.entries(inputs)) {
    if (file.startsWith("konae-node-compat:") || file.startsWith("konae-actions:") || path.relative(app, file).startsWith("node_modules/")) continue;
    for (const dependency of input.imports) {
      const request = dependency.original ?? dependency.path;
      if (dependency.path.startsWith("konae-node-compat") || request === "konae:actions" || request.startsWith("node:")) continue;
      if (/^[a-z]+:/.test(request)) throw Error("Server functions cannot import host modules or URLs.");
      const installed = path.relative(app, dependency.path).startsWith("node_modules/");
      if (!installed && (request.startsWith(".") || Object.hasOwn(inputs, dependency.path))) continue;
      const name = request.split("/").slice(0, request.startsWith("@") ? 2 : 1).join("/");
      if (!Object.hasOwn(packages, name)) throw Error(`${request} is not in app/package.json dependencies.`);
    }
  }
}

async function bundle(root: string, entries: string[], tsconfig?: string, server?: {
  packages: Record<string, string>; actions: string;
}) {
  const app = await realpath(root);
  const plugins = [sourcePlugin(app, !!server)];
  const handled = new Set<string>();
  if (!server) plugins.push(browserModulesPlugin(app, handled));
  if (server) plugins.push(...functionBuildPlugins(server.actions, detail => {
    throw Object.assign(Error(detail.message), { code: detail.code });
  }) as unknown as Bun.BunPlugin[]);
  const result = await Bun.build({
    root: app, entrypoints: entries.map(entry => path.join(app, entry)), tsconfig, plugins,
    target: "browser", format: "esm", minify: true, splitting: false, env: "disable",
    define: server ? globals : { "process.env.NODE_ENV": '"production"' },
    naming: "[dir]/[name]-[hash].[ext]", metafile: true, throw: false,
  });
  if (!result.success) throw Error(result.logs.map(log => log.message).join("\n"));
  const { inputs, outputs } = result.metafile!;
  if (server) checkPackages(inputs, app, server.packages);
  else checkBrowserModules(inputs, app, handled);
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

export function bunTools(source: SourceFiles, projects?: TypeProject[]): Partial<StandardTools> {
  return {
    checkGuestTypes: (work, entries) => checkGuestTypes(work, entries, projects),
    buildStandardPages: options => buildStandardPages({
      ...options,
      compileModule: async (app: string, entry: string) => {
        const page = (await bundle(app, [entry], options.tsconfig)).get(entry);
        if (!page) throw Error("The local builder produced no JavaScript.");
        return page;
      },
    }),
    async bundleFunctions(app: string, manifest: FunctionsManifest, _contract, _development,
      actions = "export function actions(context) { return context.actions; }", _external, tsconfig) {
      const packages = JSON.parse(source.files["package.json"] ?? "{}").dependencies ?? {};
      for (const [name, version] of Object.entries(packages)) pinnedPackageVersion(name, version);
      const entries = [...new Set(Object.values(manifest.functions).map(fn => fn.entry))];
      const scripts = await bundle(app, entries, tsconfig, { packages, actions });
      const bundles = Object.fromEntries(Object.entries(manifest.functions).map(([name, fn]) => {
        const output = scripts.get(fn.entry);
        if (!output) throw Object.assign(Error(`Function ${name} bundle must be a self-contained ESM module exporting handle.`), { code: "function.bundle-contract" });
        return [name, output.script];
      }));
      return { version: 1, abi: FUNCTIONS_ABI, manifest, bundles };
    },
  };
}
