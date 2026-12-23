import { realpath, readFile, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { FUNCTIONS_ABI, hasDynamicFunctionImport, type FunctionsManifest } from "../src/kernel/functions";
import { buildStandardPages } from "../src/lib/local-builder.js";
import { functionBuildPlugins, pinnedPackageVersion } from "../src/lib/node-compat.js";
import type { SourceFiles } from "../src/lib/source-files";
import { appTypeScriptConfig } from "../src/lib/typecheck-app.mjs";
import type { TypeProject } from "./portable-type-config";
import type { StandardTools } from "./standard-build";

async function checkGuestTypes(work: string, entries: string[], projects?: TypeProject[]) {
  const functions = entries.filter(entry => /\.(?:[cm]?ts|tsx)$/.test(entry)).map(entry => path.join(work, "app", entry));
  const created: string[] = [];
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
      for (const project of projects) {
        const file = temporary(project.file);
        const relative = (target: string) => path.relative(path.dirname(file), target);
        const extra = project.file === "tsconfig.json" ? [...functions, ...declarations] : declarations;
        await save(file, {
          extends: "./" + path.basename(project.file),
          compilerOptions: project.compilerOptions,
          files: [...(project.files ?? []), ...extra.map(relative)],
          include: project.includeAll ? ["**/*"] : undefined,
          references: project.references.map(ref => ({ path: relative(temporary(ref)) })),
        });
      }
    } else {
      await save(path.join(work, "konae-" + id + ".json"), {
        ...appTypeScriptConfig,
        compilerOptions: { strict: false, noUncheckedSideEffectImports: false, ...appTypeScriptConfig.compilerOptions },
        files: functions.length ? functions : undefined,
      });
    }
    await runCheck(work, created[0], created.length > 1);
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
  if (code !== 0) throw Error(`The type check failed.\n${out}${err}`);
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
        if (/\b(?:require|import)\b/.test(code) && hasDynamicFunctionImport(code)) {
          throw Error("Server functions require a literal module name for import() and require().");
        }
        let prefix = "";
        if (/\bBuffer\b/.test(code)) prefix += 'import { Buffer as __konaeBuffer } from "node:buffer";\n';
        if (/\bprocess\b/.test(code)) {
          prefix += 'import __konaeProcess from "node:process";\n';
          prefix += relative.startsWith("node_modules/")
            ? 'const __konaeNodeEnv = "production";\n'
            : "const __konaeNodeEnv = __konaeProcess.env.NODE_ENV;\n";
        }
        if (prefix) return { contents: prefix + code.replace(/^#![^\n]*/, ""), loader };
      });
    },
  };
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
