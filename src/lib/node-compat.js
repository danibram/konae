import { providers } from "./node-compat-providers.js";

const builtins = new Set([
  ...providers.keys(), "assert", "async_hooks", "child_process", "cluster", "console", "constants",
  "crypto", "dgram", "dns", "domain", "fs", "http", "http2", "https", "module", "net",
  "inspector", "os", "path", "perf_hooks", "punycode", "querystring", "readline", "repl", "sea", "sqlite", "stream",
  "string_decoder", "sys", "timers", "tls", "trace_events", "tty", "url", "util", "v8",
  "test", "vm", "wasi", "worker_threads", "zlib",
]);

const globals = "konae:node-globals";
const globalsSource = 'export { Buffer } from "node:buffer"; export { default as process } from "node:process";';

export function builtinName(specifier, importer) {
  if (specifier.startsWith("node:")) return specifier.slice(5);
  if (importer.startsWith("https://esm.sh/")) {
    try {
      const url = new URL(specifier, importer);
      const match = url.origin === "https://esm.sh" && url.pathname.match(/^\/node\/(.+)\.mjs$/);
      if (match) return match[1];
    } catch { return undefined; }
  }
  if (specifier.endsWith("/")) return undefined;
  const root = specifier.split("/")[0];
  return builtins.has(root) ? specifier : undefined;
}

export function nodeCompatPlugin(loadProvider = async (name) => providers.get(name), onUnsupported) {
  return {
    name: "konae-node-compat",
    setup(build) {
      build.onResolve({ filter: /.*/ }, ({ path, importer, kind }) => {
        if (path === globals) return { path, namespace: "konae-node-compat" };
        if (kind === "entry-point") return;
        const name = builtinName(path, importer);
        if (name === undefined) return;
        if (providers.has(name)) {
          return { path: name, namespace: kind === "require-call" ? "konae-node-compat-require" : "konae-node-compat", sideEffects: false };
        }
        const message = `Server functions cannot import the Node.js module node:${name}.`;
        const detail = { code: "function.node-module-unsupported", message };
        if (onUnsupported) return onUnsupported(detail);
        return { errors: [{ text: message, detail }] };
      });
      build.onLoad({ filter: /.*/, namespace: "konae-node-compat-require" }, ({ path }) => ({
        contents: `import mod from "node:${path}"; module.exports = mod;`, loader: "js",
      }));
      build.onLoad({ filter: /.*/, namespace: "konae-node-compat" }, async ({ path }) => ({
        contents: path === globals ? globalsSource : await loadProvider(path), loader: "js",
      }));
    },
  };
}

export function functionBuildPlugins(actionsSource, onUnsupported) {
  return [nodeCompatPlugin(undefined, onUnsupported), {
    name: "konae-actions",
    setup(build) {
      build.onResolve({ filter: /^konae:actions$/ }, () => ({ path: "konae:actions", namespace: "konae-actions" }));
      build.onLoad({ filter: /.*/, namespace: "konae-actions" }, () => ({ contents: actionsSource, loader: "js" }));
    },
  }];
}

export function pinnedPackageVersion(name, version) {
  if (typeof version !== "string" || !/^\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/.test(version)) {
    throw Error(`package.json asks for ${name} ${JSON.stringify(version)}. Name an exact version, such as "1.2.3", so every build gets the same code.`);
  }
  return version;
}

export async function bundleFunctionEntries(functions, build, invalid = (message) =>
  Object.assign(new Error(message), { code: "function.bundle-contract" })) {
  const entries = new Map();
  for (const { entry } of Object.values(functions)) {
    if (!entries.has(entry)) entries.set(entry, `fn-${entries.size}`);
  }
  if (!entries.size) return {};
  const result = await build(Array.from(entries, ([entry, out]) => ({ in: `./${entry}`, out })));
  const files = new Map(result.outputFiles.map(file => [file.path.split(/[\\/]/).pop(), file]));
  const bundles = {};
  for (const [name, { entry }] of Object.entries(functions)) {
    const filename = `${entries.get(entry)}.js`;
    const output = result.metafile.outputs[`out/${filename}`];
    const file = files.get(filename);
    if (!file || !output || output.cssBundle || output.imports.length || !output.exports.includes("handle")) {
      throw invalid(`Function ${name} bundle must be a self-contained ESM module exporting handle.`);
    }
    bundles[name] = file.text;
  }
  return bundles;
}

export function nodeCompatGlobals() { return globals; }

export function nodeCompatBuildError(error) {
  const item = error?.errors?.find((entry) => entry.detail?.code === "function.node-module-unsupported");
  const details = item?.detail;
  if (details) return Object.assign(new Error(details.message), {
    code: details.code,
    detail: item.location ? { importer: item.location.file, line: item.location.line, column: item.location.column } : undefined,
  });
  return error;
}
