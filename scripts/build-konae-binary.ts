import { chmod, mkdtemp, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";
import { createHash } from "node:crypto";
import { bundleGuestRecipe, readCliResources } from "./guest-toolchain.resources";
import { version } from "../package.json";
import { appBunVersion } from "./native-bun";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const os = process.platform === "darwin" ? "darwin" : process.platform === "linux" ? "linux" : undefined;
const arch = process.arch === "arm64" ? "arm64" : process.arch === "x64" ? "x64" : undefined;
if (!os || !arch) throw Error(`No konae binary release target for ${process.platform}/${process.arch}.`);

// `konae dev` builds apps with the Bun inside this binary.
if (Bun.version !== appBunVersion) throw Error(`Compile konae with Bun ${appBunVersion}. This is Bun ${Bun.version}.`);

const esbuildPlatform = `${process.platform === "darwin" ? "darwin" : "linux"}-${arch}`;
const output = path.resolve(process.env.KONAE_BINARY_OUTFILE ?? path.join(root, `out/konae-${version}-${os}-${arch}`));
const embeddedResources = await readCliResources(root);
const recipe = await bundleGuestRecipe(root, embeddedResources);
const scratch = await mkdtemp(path.join(root, "scripts/.konae-compile-"));
const generated = path.join(scratch, "main.ts");
const recipeFile = path.join(scratch, "recipe.mjs");
const recipeDigest = createHash("sha256").update(recipe).digest("hex");
const source = `
import { chmod, mkdtemp, readFile, writeFile } from "node:fs/promises";
import { rmSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import recipeFile from "./recipe.mjs" with { type: "file" };
import nativeEsbuild from "@esbuild/${esbuildPlatform}/bin/esbuild" with { type: "file" };

const args = process.argv.slice(2);
const command = args[0] === "--" ? args[1] : args[0];
if (!["build", "build-profile", "dependencies-edit", "__guest-job"].includes(command)) {
  const directory = await mkdtemp(path.join(tmpdir(), "konae-esbuild-"));
  const executable = path.join(directory, "esbuild");
  await writeFile(executable, await readFile(nativeEsbuild));
  await chmod(executable, 0o755);
  process.env.ESBUILD_BINARY_PATH = executable;
  process.on("exit", () => { try { rmSync(directory, { recursive: true, force: true }); } catch {} });
}
(globalThis as typeof globalThis & { __KONAE_RESOURCES__: unknown }).__KONAE_RESOURCES__ = ${JSON.stringify(embeddedResources)};
globalThis.__KONAE_GUEST_RECIPE__ = { file: recipeFile, size: ${recipe.byteLength}, sha256: "${recipeDigest}" };
const cli = await import("../konae");
await cli.main().catch((error) => { console.error(error instanceof Error ? error.message : error); process.exitCode = 1; });
`;

try {
  await writeFile(recipeFile, recipe);
  await writeFile(generated, source);
  const build = await Bun.build({
    entrypoints: [generated], packages: "bundle",
    compile: { outfile: output, executablePath: process.execPath },
    plugins: [{
      name: "raw-sql",
      setup(build) {
        build.onResolve({ filter: /\.sql\?raw$/ }, ({ path: request, importer }) => ({
          path: path.resolve(path.dirname(importer), request.slice(0, -"?raw".length)), namespace: "raw-sql" }));
        build.onLoad({ filter: /\.sql$/, namespace: "raw-sql" }, async ({ path }) => ({
          contents: await Bun.file(path).text(), loader: "text" }));
      } }] });
  if (!build.success) throw new AggregateError(build.logs, `Bun failed to compile ${output}.`);
} finally {
  await rm(scratch, { recursive: true, force: true });
}
await chmod(output, 0o755);
console.log(`Built ${output}`);
