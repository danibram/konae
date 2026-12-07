import { readFile, readdir } from "node:fs/promises";
import path from "node:path";
import { build } from "esbuild";
import { createHash } from "node:crypto";
import kernelFile from "unkernel/unkernel.wasm" with { type: "file" };
import manifest from "./guest-toolchain.manifest.json";
import { appBuildSupportModule } from "./app-build-support";

export async function readCliResources(root: string) {
  const read = (file: string) => readFile(path.join(root, file), "utf8");
  const directory = "node_modules/typescript/lib";
  const names = (await readdir(path.join(root, directory))).filter(name => /^lib\..+\.d\.ts$/.test(name)).sort();
  return {
    templates: await read("kernel-rs/konae/src/project-templates.json"),
    runtime: await read("src/mcp/runtime.js"),
    staticArtifact: await read("src/lib/static-artifact.js"),
    localBuilder: await read("src/lib/local-builder.js"),
    typecheckApp: await read("src/lib/typecheck-app.mjs"),
    nodeCompat: await read("src/lib/node-compat.js"),
    nodeCompatProviders: await read("src/lib/node-compat-providers.js"),
    parserSource: await read("node_modules/@babel/parser/lib/index.js"),
    parserLicense: await read("node_modules/@babel/parser/LICENSE"),
    typeScriptLibs: Object.fromEntries(await Promise.all(names.map(async name => [name, await read(directory + "/" + name)]))),
  };
}

export async function bundleGuestRecipe(root: string, resources?: Awaited<ReturnType<typeof readCliResources>>) {
  const kernel = await readFile(kernelFile);
  if (kernel.length !== manifest.kernel.size || createHash("sha256").update(kernel).digest("hex") !== manifest.kernel.sha256) {
    throw Error("The installed Unkernel Wasm does not match the guest toolchain manifest.");
  }
  const result = await build({
    absWorkingDir: root,
    stdin: {
      contents: 'const entry = await import("./scripts/guest-entry"); await entry.main();',
      resolveDir: root,
    },
    banner: { js: `globalThis.__KONAE_RESOURCES__ = ${JSON.stringify(resources ?? await readCliResources(root))};` },
    loader: { ".sql": "text" },
    bundle: true, write: false, format: "esm", platform: "node", target: "node26",
    define: { "import.meta.main": "false" },
    external: ["typescript", "esbuild"],
    plugins: [{
      name: "konae-guest",
      setup(build) {
        build.onLoad({ filter: /[/\\]src[/\\]lib[/\\]app-build-support\.ts$/ }, () => ({ contents: appBuildSupportModule() }));
        build.onResolve({ filter: /^(bun:.*|\.\/guest-(build-cli|build-job|toolchain))$/ }, ({ path }) => ({ path, external: true, sideEffects: false }));
      },
    }],
    treeShaking: true,
  });
  return result.outputFiles[0].contents;
}
