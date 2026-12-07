import { build, transform } from "esbuild";
import path from "node:path";
import { readFile, realpath } from "node:fs/promises";
import { nodeCompatBuildError, nodeCompatGlobals, nodeCompatPlugin } from "./node-compat.js";

export async function buildStandardPages({ app, paths, read, development, runtime, sdk, routing, warn, assembleStaticArtifact, appEntry, onExternalInput, tsconfig }) {
  const bundles = new Map();
  const bundle = (relative) => {
    if (!bundles.has(relative)) bundles.set(relative, bundleModule(app, relative, development, onExternalInput, tsconfig));
    return bundles.get(relative);
  };
  return assembleStaticArtifact({
    paths,
    read,
    compile: async () => {
      const entry = appEntry(paths);
      const { script, styles } = entry ? await bundle(entry) : { script: "", styles: "" };
      const sourceStyles = paths.includes("styles.css") ? await read("styles.css") : "";
      const css = typeof sourceStyles === "string" ? sourceStyles : new TextDecoder().decode(sourceStyles);
      return { script, styles: [css, styles].filter(Boolean).join("\n") };
    },
    bundle,
    runtime,
    sdk,
    routing,
    warn,
  });
}

export async function bundleModule(app, entry, development = false, onExternalInput, tsconfig) {
  app = await realpath(app);
  const result = await build({
    entryPoints: [path.join(app, entry)], absWorkingDir: path.resolve(app), bundle: true, write: false,
    platform: "browser", format: "esm", target: "es2022", outdir: "out", jsx: "automatic", metafile: !!onExternalInput, tsconfig,
    plugins: [{ name: "server-source-boundary", setup(build) {
      build.onLoad({ filter: /.*/ }, (args) => {
        if (path.relative(path.resolve(app), args.path).startsWith(`functions${path.sep}`)) return { errors: [{ text: "Server function sources cannot be imported by a browser entry." }] };
      });
    } }],
    minify: !development, define: { "process.env.NODE_ENV": JSON.stringify(development ? "development" : "production") },
  });
  reportExternalInputs(app, result.metafile, onExternalInput);
  const script = result.outputFiles.find((file) => file.path.endsWith(".js"))?.text;
  if (script === undefined) throw Error("The local builder produced no JavaScript.");
  return { script, styles: result.outputFiles.find((file) => file.path.endsWith(".css"))?.text ?? "" };
}

function reportExternalInputs(app, metafile, onExternalInput) {
  if (onExternalInput && Object.keys(metafile.inputs)
    .some(file => path.relative(app, path.resolve(app, file)).startsWith(`..${path.sep}`))) onExternalInput();
}

/** @param {() => void} [onExternalInput] */
/** @param {string} [tsconfig] */
export async function bundleFunctions(app, manifest, actionContract, development = false, actionsModuleSource = "export function actions(context) { return context.actions; }\n", onExternalInput, tsconfig) {
  app = await realpath(app);
  const bundles = {};
  const packages = JSON.parse(await readFile(path.join(app, "package.json"), "utf8").catch((error) => {
    if (error.code === "ENOENT") return "{}";
    throw error;
  })).dependencies ?? {};
  for (const [name, version] of Object.entries(packages)) {
    if (typeof version !== "string" || !/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/.test(version)) {
      throw Error(`package.json asks for ${name} ${JSON.stringify(version)}. Name an exact version, such as "1.2.3", so every build gets the same code.`);
    }
  }
  for (const [name, declaration] of Object.entries(manifest.functions)) {
    let result;
    try { result = await build({
      entryPoints: [path.join(app, declaration.entry)], absWorkingDir: path.resolve(app), bundle: true, write: false,
      platform: "browser", format: "esm", target: "es2022", outdir: "out", metafile: true, tsconfig,
      minify: !development, logOverride: { "unsupported-dynamic-import": "error", "unsupported-require-call": "error" },
      inject: [nodeCompatGlobals()], define: { process: "process", global: "globalThis" },
      plugins: [nodeCompatPlugin(), { name: "konae-actions", setup(build) {
        build.onResolve({ filter: /^konae:actions$/ }, () => ({ path: "konae:actions", namespace: "konae-actions" }));
        build.onLoad({ filter: /.*/, namespace: "konae-actions" }, () => ({ contents: actionsModuleSource, loader: "js" }));
      } }, { name: "npm-node-env", setup(build) {
        build.onLoad({ filter: /\.[cm]?js$/ }, async (args) => {
          if (!args.path.includes(`${path.sep}node_modules${path.sep}`)) return;
          const source = await readFile(args.path, "utf8");
          if (!source.includes("NODE_ENV")) return { contents: source, resolveDir: path.dirname(args.path), loader: "js" };
          const compiled = await transform(source, { loader: "js", sourcefile: args.path, define: {
            "process.env.NODE_ENV": '"production"', "global.process.env.NODE_ENV": '"production"',
          } });
          return { contents: compiled.code, resolveDir: path.dirname(args.path), loader: "js" };
        });
      } }, { name: "declared-server-packages", setup(build) {
        const checkingLocalAlias = Symbol();
        build.onResolve({ filter: /.*/ }, async (args) => {
          if (args.kind === "entry-point" || args.pluginData === checkingLocalAlias) return;
          if (!args.importer.includes(`${path.sep}node_modules${path.sep}`) && (args.path.startsWith(".") || path.isAbsolute(args.path))) {
            const resolved = path.resolve(path.dirname(args.importer), args.path);
            if (!resolved.startsWith(path.resolve(app) + path.sep)) return { errors: [{ text: "Server functions can import source files only from app/." }] };
          }
          if (args.path.startsWith(".") || path.isAbsolute(args.path)) return;
          if (args.path.startsWith("node:") || /^[a-z]+:/.test(args.path)) return { errors: [{ text: "Server functions cannot import host modules or URLs." }] };
          const parts = args.path.split("/");
          const dependency = parts.slice(0, args.path.startsWith("@") ? 2 : 1).join("/");
          if (!args.importer.includes(`${path.sep}node_modules${path.sep}`) && !Object.hasOwn(packages, dependency)) {
            const resolved = await build.resolve(args.path, {
              importer: args.importer, namespace: args.namespace, resolveDir: args.resolveDir,
              kind: args.kind, pluginData: checkingLocalAlias,
            });
            if (!resolved.errors.length && resolved.namespace === "file"
                && resolved.path.startsWith(app + path.sep) && !resolved.path.includes(`${path.sep}node_modules${path.sep}`)) {
              return { path: resolved.path };
            }
            return { errors: [{ text: `${args.path} is not in app/package.json dependencies.` }] };
          }
        });
      } }],
    }); } catch (error) { throw nodeCompatBuildError(error); }
    reportExternalInputs(app, result.metafile, onExternalInput);
    const output = Object.entries(result.metafile.outputs).find(([file]) => file.endsWith(".js"));
    if (!output || output[1].imports.length || !output[1].exports.includes("handle") || result.outputFiles.length !== 1) {
      throw Object.assign(new Error(`Function ${name} bundle must be a self-contained ESM module exporting handle.`), { code: "function.bundle-contract" });
    }
    bundles[name] = result.outputFiles[0].text;
  }
  return { version: 1, abi: "konae-functions/1", manifest, bundles };
}
