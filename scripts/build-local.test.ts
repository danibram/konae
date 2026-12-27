import { afterEach, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { readBuildGeneration } from "./build-generation";
import { buildLocal } from "./konae";
import { exportLocal } from "./native-release.testing";
import { requirePortableTypeConfig } from "./portable-type-config";
import { exportDirectories, readSourceTree } from "./source-tree";
import { resolveBuildRecipe } from "./build-recipe";
import { generatedBuildCommand, generatedBuildScript } from "../src/lib/app-folder";

const folders: string[] = [];
const settings = { id: "recipes", name: "Recipes", slug: "recipes", kernel: "0.14.4", visibility: "public", manifest: {}, modules: { functions: { on: true } } };
const functions = Object.fromEntries(["alpha", "beta"].map(name => ([name, {
  entry: `functions/${name}.ts`, mount: `/api/${name}`, methods: ["GET"], access: "anonymous",
}])));

test("a root file cannot hide a similarly named empty directory", async () => {
  const root = await folder();
  await mkdir(path.join(root, "app/asset"));
  await put(root, "app/assets", "file");
  const source = await readSourceTree(path.join(root, "app"));
  expect(exportDirectories(undefined, source)).toContain("asset");
});

test("the guest accepts the generated wrapper and rejects a different script at the same path", async () => {
  const root = await folder();
  await put(root, "package.json", JSON.stringify({ scripts: { build: generatedBuildCommand } }));
  const source = await readSourceTree(path.join(root, "app"));
  await put(root, "scripts/build.mjs", generatedBuildScript());
  await expect(resolveBuildRecipe(root, source, { allowLegacy: false })).resolves.toMatchObject({ kind: "generated" });
  await put(root, "scripts/build.mjs", "console.log('own recipe');");
  await expect(resolveBuildRecipe(root, source, { allowLegacy: false })).rejects.toThrow("custom root build script");
  await expect(resolveBuildRecipe(root, source, { allowLegacy: true })).resolves.toMatchObject({ kind: "legacy" });
});
async function put(root: string, file: string, contents: string | Uint8Array) {
  const target = path.join(root, file);
  await mkdir(path.dirname(target), { recursive: true });
  await writeFile(target, contents);
}

async function folder() {
  const root = await mkdtemp(path.join(tmpdir(), "konae-recipe-"));
  folders.push(root);
  await put(root, "konae.json", JSON.stringify(settings));
  await put(root, "app/index.html", '<main class="label"><img src="logo.bin">Recipe</main>');
  await put(root, "app/public/logo.bin", Uint8Array.of(0, 0xfd, 0xff));
  await put(root, "app/src/main.tsx", 'import "./theme.css"; import { label } from "../shared"; document.body.dataset.label = label;');
  await put(root, "app/src/theme.css", ".label { color: red }");
  await put(root, "app/shared.ts", 'export const label = "shared-label";');
  await put(root, "app/functions.json", JSON.stringify({ version: 1, functions }));
  await put(root, "app/functions/alpha.ts", 'import { label } from "../shared"; export function handle() { return new Response(label); }');
  await put(root, "app/functions/beta.ts", 'export function handle() { return new Response("source-beta"); }');
  return root;
}

test("a local build checks assets beside app/ before leaving them out of dist", async () => {
  const root = await folder();
  await put(root, "app/index.html", '<main><img src="/assets/icons/logo.png"></main>');
  await expect(buildLocal(root)).rejects.toThrow("no assets/icons/logo.png");
  await put(root, "assets/icons/logo.png", Uint8Array.of(1, 2, 3));
  const result = await buildLocal(root);
  expect(result.artifact.files["index.html"]).toContain("/assets/icons/logo.png");
  expect(result.artifact.files["assets/icons/logo.png"]).toBeUndefined();
}, 30_000);

const recipeScript = (server: boolean, end = "") => `
import { mkdir, writeFile } from "node:fs/promises";
console.log("recipe invocation");
await mkdir("dist");
await writeFile("dist/index.html", "<main>authored-page</main>");
${server ? `
await mkdir("server");
for (const name of ["alpha", "beta"]) {
  await writeFile("server/" + name + ".mjs", 'export const handle = () => new Response("authored-' + name + '");\\n');
}` : ""}
${end}
`;

async function recipe(root: string, version: 1 | 2, code: string, build = "node scripts/build.mjs") {
  const files = ["package.json", "package-lock.json"];
  if (code) files.push("scripts/build.mjs");
  const pkg = { name: "recipe", private: true, scripts: { build } };
  await put(root, "app/build.json", JSON.stringify({ version, files, ...(version === 2 ? { server: "recipe" } : {}) }));
  await put(root, "app/build/package.json", JSON.stringify(pkg));
  await put(root, "app/build/package-lock.json", '{"name":"recipe","lockfileVersion":3,"packages":{"":{"name":"recipe"}}}');
  if (code) await put(root, "app/build/scripts/build.mjs", code);
}

afterEach(async () => { await Promise.all(folders.splice(0).map(folder => rm(folder, { recursive: true, force: true }))); });

test("native builds resolve TypeScript extends in the app folder and expire export after a base config edit", async () => {
  const root = await folder();
  await put(root, "tsconfig.json", JSON.stringify({
    extends: "./config/tsconfig.base.json", references: [{ path: "./types" }] }));
  await put(root, "types/tsconfig.json", JSON.stringify({
    compilerOptions: { composite: true }, files: ["./types.d.ts"] }));
  await put(root, "types/types.d.ts", "declare const fixture: string;");
  const config = (noImplicitAny: boolean) => ({
    compilerOptions: { noImplicitAny, baseUrl: "../app", paths: { "@fixture/label": ["shared.ts"] } }, include: ["../app/src"] });
  await put(root, "config/tsconfig.base.json", JSON.stringify({
...config(false) }));
  await put(root, "app/src/main.tsx", 'import { label } from "@fixture/label"; function render(value) { return String(value); } document.body.dataset.label = render(label);');
  await put(root, "app/functions/beta.ts", 'import { label } from "@fixture/label"; export function handle() { return new Response(label); }');
  for (const development of [true, false]) {
    const build = await buildLocal(root, { development });
    expect(build.artifact.files["index.html"]).toContain("shared-label");
    expect(build.serverArtifact?.bundles.beta).toContain("shared-label");
  }
  const previous = await readBuildGeneration(root);
  expect(previous?.provenance?.configDigest).toMatch(/^[a-f0-9]{64}$/);

  await put(root, "types/tsconfig.json", JSON.stringify({
    compilerOptions: { composite: true, strict: true }, files: ["./types.d.ts"] }));
  await exportLocal(root, path.join(root, "ref-output"));
  const updated = await readBuildGeneration(root);
  expect(updated?.provenance?.configDigest).not.toBe(previous?.provenance?.configDigest);
  expect(updated?.artifactDigest).toBe(previous?.artifactDigest);

  await put(root, "config/tsconfig.base.json", JSON.stringify(config(true)));
  await expect(exportLocal(root, path.join(root, "output"))).rejects.toThrow("TS7006");
  expect(await readBuildGeneration(root)).toEqual(updated);
}, 25_000);

test("the portable TypeScript configuration builds aliases in pages and Functions using the managed recipe", async () => {
  const root = await folder();
  await put(root, "app/tsconfig.json", JSON.stringify({
    extends: "./config/base.json", compilerOptions: { paths: {
      "@fixture/label": ["../shared.ts"], "@fixture/suffix": ["${configDir}/suffix.ts"] } } }));
  const config = (baseUrl: string) => JSON.stringify({
    compilerOptions: { target: "ES2022", module: "ESNext", moduleResolution: "Bundler", baseUrl }, include: ["../src", "../functions"] });
  await put(root, "app/config/base.json", config("../src"));
  await put(root, "app/suffix.ts", 'export const suffix = "portable-config-dir";');
  await put(root, "app/src/shared.ts", 'export const label = "changed-via-config";');
  await put(root, "app/src/main.tsx", 'import { label } from "@fixture/label"; import { suffix } from "@fixture/suffix"; document.body.dataset.label = label + suffix;');
  await put(root, "app/functions/beta.ts", 'import { label } from "@fixture/label"; export function handle() { return new Response(label); }');
  const native = await buildLocal(root);
  expect(native.artifact.files["index.html"]).toContain("shared-label");
  expect(native.artifact.files["index.html"]).toContain("portable-config-dir");
  expect(native.serverArtifact?.bundles.beta).toContain("shared-label");
  const before = await readBuildGeneration(root);
  expect(before?.provenance?.configDigest).toBeUndefined();
  const exported = path.join(root, "exported");
  await exportLocal(root, exported);
  expect(await readFile(path.join(exported, "app/config/base.json"), "utf8")).toBe(config("../src"));
  const managed = await buildLocal(exported, { managed: true });
  expect(managed.artifact).toEqual(native.artifact);
  expect(managed.serverArtifact).toEqual(native.serverArtifact);

  await put(root, "app/config/base.json", config("../src/alternate"));
  const updated = await buildLocal(root);
  expect(updated.artifact.files["index.html"]).toContain("changed-via-config");
  expect(updated.serverArtifact?.bundles.beta).toContain("changed-via-config");
  expect((await readBuildGeneration(root))?.provenance?.candidateDigest).not.toBe(before?.provenance?.candidateDigest);
}, 25_000);

test("the portable config names a missing extends file before bundling", async () => {
  const root = await folder();
  await put(root, "app/tsconfig.json", '{"extends":"./config/base.json"}');
  await expect(buildLocal(root, { managed: true })).rejects.toThrow("Include app/config/base.json as a text file in the build sources.");
}, 20_000);

test("the portable config checks JavaScript when it asks for checkJs", async () => {
  const root = await folder();
  await rm(path.join(root, "app/src"), { recursive: true });
  await rm(path.join(root, "app/functions"), { recursive: true });
  await rm(path.join(root, "app/functions.json"));
  await put(root, "app/tsconfig.json", '{"compilerOptions":{"checkJs":true,"allowJs":true},"files":["app.js"]}');
  await put(root, "app/app.js", '/** @type {number} */\nconst count = "wrong";\ndocument.body.textContent = String(count);');
  await expect(buildLocal(root, { managed: true })).rejects.toThrow("TS2322");
});

test.each(["page", "Function"])("native export rebuilds when a %s alias bundled a file outside the source snapshot", async (producer) => {
  const root = await folder();
  await put(root, "tsconfig.json", JSON.stringify({
    compilerOptions: { paths: { "@fixture/root": ["./local-label.ts"] } }, include: ["app/src"] }));
  if (producer === "page") {
    await put(root, "app/src/main.tsx", 'import { label } from "@fixture/root"; document.body.dataset.label = label;');
  } else {
    await put(root, "app/package.json", JSON.stringify({ dependencies: { "@fixture/root": "1.0.0" } }));
    await put(root, "app/functions/beta.ts", 'import { label } from "@fixture/root"; export function handle() { return new Response(label); }');
  }
  await put(root, "local-label.ts", 'export const label = "label-before";');
  const first = await buildLocal(root);
  expect(producer === "page" ? first.artifact.files["index.html"] : first.serverArtifact?.bundles.beta).toContain("label-before");
  expect((await readBuildGeneration(root))?.provenance?.externalInputs).toBe(true);

  await put(root, "local-label.ts", 'export const label = "label-after";');
  const output = path.join(root, "output");
  await exportLocal(root, output);
  const outputFile = producer === "page" ? "dist/index.html" : "server/beta.mjs";
  expect(await readFile(path.join(output, outputFile), "utf8")).toContain("label-after");
}, 25_000);

test("v1 runs an authored script with the generated entry name and bundles the declared Functions", async () => {
  const root = await folder();
  await recipe(root, 1, recipeScript(false));
  const result = await buildLocal(root);
  expect(result.artifact.files["index.html"]).toBe("<main>authored-page</main>");
  expect(result.serverArtifact?.bundles.beta).toContain("source-beta");
  const previous = await readBuildGeneration(root);
  expect((await buildLocal(root, { customBuild: false })).serverArtifact).toEqual(result.serverArtifact);
  await put(root, "app/functions/beta.ts", 'export function handle() { return new Response("edited-beta"); }');
  await expect(buildLocal(root, { customBuild: false })).rejects.toThrow("need a production build");
  await recipe(root, 1, recipeScript(true));
  await expect(buildLocal(root)).rejects.toThrow('Build recipe v1 wrote server/. Use version 2 with "server": "recipe"');
  expect(await readBuildGeneration(root)).toEqual(previous);
  expect(await readFile(path.join(root, "dist/index.html"), "utf8")).toBe("<main>authored-page</main>");
}, 20000);

test("v2 preserves recipe ESM bytes and validates an optional manifest against the frozen declarations", async () => {
  const root = await folder();
  await recipe(root, 2, recipeScript(true));
  const built = await buildLocal(root);
  const bytes = 'export const handle = () => new Response("authored-beta");\n';
  expect(built.serverArtifact?.bundles.beta).toBe(bytes);
  const previous = await readBuildGeneration(root);

  const manifest = await readFile(path.join(root, "server/manifest.json"), "utf8");
  await recipe(root, 2, recipeScript(true, `await writeFile("server/manifest.json", ${JSON.stringify(manifest)});`));
  await buildLocal(root);
  const withManifest = await readBuildGeneration(root);
  expect(withManifest?.artifactDigest).toBe(previous?.artifactDigest);
  expect(withManifest?.provenance?.candidateDigest).not.toBe(previous?.provenance?.candidateDigest);
  expect((await buildLocal(root, { customBuild: false })).serverArtifact?.bundles.beta).toBe(bytes);
  await put(root, "app/functions/beta.ts", 'export function handle() { return new Response("edited-beta"); }');
  await expect(buildLocal(root, { customBuild: false })).rejects.toThrow("need a production build");

  const wrongHash = JSON.parse(manifest);
  wrongHash.hashes.beta = "0".repeat(64);
  await recipe(root, 2, recipeScript(true, `await writeFile("server/manifest.json", ${JSON.stringify(JSON.stringify(wrongHash))});`));
  await expect(buildLocal(root)).rejects.toThrow("Server Artifact hashes do not match its bundles.");
  expect(await readBuildGeneration(root)).toEqual(withManifest);

  const wrongManifest = JSON.parse(manifest);
  wrongManifest.manifest.functions.beta.mount = "/api/another";
  await recipe(root, 2, recipeScript(true, `await writeFile("server/manifest.json", ${JSON.stringify(JSON.stringify(wrongManifest))});`));
  await expect(buildLocal(root)).rejects.toThrow("Server Artifact manifest does not match functions.json.");
  expect(await readFile(path.join(root, "server/beta.mjs"), "utf8")).toBe(bytes);
}, 20000);

test("a legacy build failure restores both compatibility trees and the generation", async () => {
  const root = await folder();
  await mkdir(path.join(root, "node_modules"));
  await put(root, "package.json", '{"scripts":{"build":"node make.mjs"}}');
  await put(root, "make.mjs", recipeScript(false));
  await buildLocal(root);
  const previous = await readBuildGeneration(root);
  const old = await readFile(path.join(root, "server/beta.mjs"));
  await put(root, "make.mjs", recipeScript(false, 'await writeFile("dist/index.html", "incomplete"); process.exitCode = 7;'));
  await expect(buildLocal(root)).rejects.toThrow("npm run build failed (7).");
  expect(await readBuildGeneration(root)).toEqual(previous);
  expect(await readFile(path.join(root, "dist/index.html"), "utf8")).toBe("<main>authored-page</main>");
  expect(await readFile(path.join(root, "server/beta.mjs"))).toEqual(old);
}, 20000);

const release = process.env.KONAE_TEST_RELEASE_CLI;
type Event = { kind: string; status?: string; text?: string; message?: string; artifactDigest?: string; inventory?: { path: string; sha256: string; size: number }[] };
async function publicBuild(root: string, options: string[] = []) {
  const executable = release ? [release] : [process.execPath, path.join(import.meta.dir, "konae.ts")];
  const child = Bun.spawn([...executable, "build", "--dir", root, "--jsonl", "--offline", ...options], { stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
  const events: Event[] = stdout.trim().split("\n").filter(Boolean).map(line => JSON.parse(line));
  return { code, events, terminal: events.at(-1), trace: stdout + stderr };
}

test("the public CLI explains how to migrate a root-only standard build configuration", async () => {
  const root = await folder();
  await put(root, "tsconfig.json", '{"extends":"./tsconfig.base.json"}');
  await put(root, "tsconfig.base.json", '{"compilerOptions":{"moduleResolution":"Bundler"}}');
  const build = await publicBuild(root);
  expect(build.code, build.trace).toBe(1);
  expect(build.trace).toContain("Move the standard build TypeScript configuration to app/tsconfig.json.");
  expect(build.terminal?.status).toBe("failed");
  expect(await readBuildGeneration(root)).toBeUndefined();
  await recipe(root, 1, recipeScript(false));
  const v1 = await publicBuild(root);
  expect(v1.code, v1.trace).toBe(1);
  expect(v1.trace).toContain("Move the standard build TypeScript configuration to app/tsconfig.json.");
  await put(root, "app/functions.json", '{"version":1,"functions":{}}');
  await expect(requirePortableTypeConfig(root, await readSourceTree(path.join(root, "app")))).resolves.toBeUndefined();
}, 20_000);

test.skipIf(!release && !process.env.KONAE_TEST_GUEST_BUILD)("the public CLI repeats v2 bytes and preserves its first generation when the last Function fails", async () => {
  const root = await folder();
  await recipe(root, 2, recipeScript(true));
  const first = await publicBuild(root);
  expect(first.code, first.trace).toBe(0);
  expect(first.terminal?.status).toBe("succeeded");
  expect(first.events.filter(event => event.text?.includes("recipe invocation"))).toHaveLength(1);
  expect(first.terminal?.artifactDigest).toBe((await readBuildGeneration(root))?.artifactDigest);
  for (const item of first.terminal?.inventory ?? []) {
    const bytes = await readFile(path.join(root, item.path));
    expect(item.size).toBe(bytes.length);
    expect(item.sha256).toBe(createHash("sha256").update(bytes).digest("hex"));
  }
  expect(await readFile(path.join(root, "server/beta.mjs"), "utf8")).toBe('export const handle = () => new Response("authored-beta");\n');

  const { abi, version, hashes, manifest } = JSON.parse(await readFile(path.join(root, "server/manifest.json"), "utf8"));
  const compact = JSON.stringify({ hashes: { beta: hashes.beta, alpha: hashes.alpha }, manifest: {
    functions: { beta: manifest.functions.beta, alpha: manifest.functions.alpha }, version: manifest.version }, abi, version });
  await recipe(root, 2, recipeScript(true, `await writeFile("server/manifest.json", ${JSON.stringify(compact)});`));
  const repeat = await publicBuild(root);
  expect(repeat.code, repeat.trace).toBe(0);
  expect(repeat.terminal?.artifactDigest).toBe(first.terminal?.artifactDigest);
  const before = await readBuildGeneration(root);

  await recipe(root, 2, recipeScript(true, 'await writeFile("dist/index.html", "partial page"); await writeFile("server/beta.mjs", "export const other = 1;");'));
  const failed = await publicBuild(root);
  expect(failed.code, failed.trace).toBe(1);
  expect(failed.trace).toContain("Function beta bundle must be a self-contained ESM module exporting handle.");
  expect(failed.terminal?.status).toBe("failed");
  expect(failed.terminal?.inventory).toBeUndefined();
  expect(await readBuildGeneration(root)).toEqual(before);
  expect(await readFile(path.join(root, "dist/index.html"), "utf8")).toBe("<main>authored-page</main>");
}, 360000);

test.skipIf(!release && !process.env.KONAE_TEST_GUEST_BUILD)("the public CLI calls the generated v1 entry and holds both artifacts on a second-Function type error", async () => {
  const root = await folder();
  await recipe(root, 1, "", "node scripts/build.mjs");
  const first = await publicBuild(root);
  expect(first.code, first.trace).toBe(0);
  expect(first.events.filter(event => event.text?.includes("Built dist/"))).toHaveLength(1);
  expect(await readFile(path.join(root, "dist/index.html"), "utf8")).toContain(".label{color:red}");
  expect(await readFile(path.join(root, "dist/logo.bin"))).toEqual(Buffer.from([0, 0xfd, 0xff]));
  expect(await readFile(path.join(root, "server/alpha.mjs"), "utf8")).toContain("shared-label");
  const before = await readBuildGeneration(root);
  await put(root, "app/functions/beta.ts", 'export function handle() { const n: number = "wrong"; return new Response(String(n)); }');
  const failed = await publicBuild(root);
  expect(failed.code, failed.trace).toBe(1);
  expect(failed.trace).toContain("app/functions/beta.ts");
  expect(failed.trace).toContain("TS2322");
  expect(await readBuildGeneration(root)).toEqual(before);
}, 180000);

test("using a pre-generation v1 dist for publication adds the standard ESM without running npm", async () => {
  const root = await folder();
  await recipe(root, 1, 'throw Error("the recipe should not run");');
  await put(root, "dist/index.html", "<main>prepared page</main>");
  const built = await buildLocal(root, { customBuild: false });
  expect(built.artifact.files["index.html"]).toBe("<main>prepared page</main>");
  expect(built.serverArtifact?.bundles.beta).toContain("source-beta");
  expect(await readBuildGeneration(root)).toBeUndefined();
}, 20000);
