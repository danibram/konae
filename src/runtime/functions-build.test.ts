import { afterEach, expect, mock, test } from "bun:test";
import * as esbuild from "esbuild";
import initSqlJs from "sql.js";
import { createCapsuleValidator } from "../agent/gate";
import { mkdtemp, mkdir, writeFile, readFile, rm, symlink } from "node:fs/promises";
import { existsSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { nodeModuleFromSource, parseFunctions, validateFunctionSources, validateServerArtifact } from "../kernel/functions";
import { bundleFunctions, bundleModule } from "../lib/local-builder.js";
import { nodeCompatPlugin } from "../lib/node-compat.js";
import { buildLocal, exportLocal } from "../../scripts/konae";
import { generatedFiles } from "../lib/app-folder";
import { createDefaultManifest } from "../deployments/manifest";
import type { MiniAppProject } from "../lib/types";

mock.module("esbuild-wasm", () => ({ initialize: async () => {}, build: esbuild.build }));
const { buildProjectInBrowser, compileProjectInBrowser } = await import("./browser-build");
const roots: string[] = [];
afterEach(async () => { await Promise.all(roots.splice(0).map((root) => rm(root, { recursive: true, force: true }))); });
const source = JSON.stringify({ version: 1, functions: { orders: { entry: "functions/orders.ts", mount: "/api/orders", methods: ["GET"], access: "anonymous" } } });
const serverCode = 'import { actions } from "konae:actions"; throw Error("SERVER_TOP_LEVEL_SENTINEL"); export const handle = (_request, context) => { actions(context); return new Response("SERVER_PRIVATE_BYTES"); };';
const files = { "index.html": "<!doctype html><html><body>Public</body></html>", "functions.json": source, "functions/orders.ts": serverCode, "package.json": '{"dependencies":{}}', "package-lock.json": '{"lockfileVersion":3}' };
const project: MiniAppProject = { id: "functions", name: "Functions", slug: "functions", manifest: { ...createDefaultManifest(), visibility: "public" }, files, directories: [], updatedAt: 0, modules: { functions: { on: true } } };
const crons = { report: { cron: "0 8 * * 1-5", function: "orders" } };
const cronFiles = {
  "functions.json": JSON.stringify({ version: 1, functions: { orders: { entry: "functions/orders.ts", access: "scheduled" } } }),
  "crons.json": JSON.stringify({ version: 1, crons }) };

async function folder(sources: Record<string, string> = files) {
  const root = await mkdtemp(path.join(tmpdir(), "konae-functions-")); roots.push(root);
  for (const [name, source] of Object.entries(sources)) { await mkdir(path.dirname(path.join(root, "app", name)), { recursive: true }); await writeFile(path.join(root, "app", name), source); }
  await writeFile(path.join(root, "konae.json"), JSON.stringify({ id: project.id, name: project.name, slug: project.slug, kernel: "0.12.1", manifest: {}, visibility: "public", modules: project.modules }));
  return root;
}

test("the cron guide builds with the scheduled Action and rejects an undeclared call", async () => {
  const guide = await readFile("docs/functions.md", "utf8");
  const section = guide.split("## Run a function on a cron schedule")[1].split("\n## ")[0];
  const recipe = Object.fromEntries([...section.matchAll(/^```\w+ app\/(\S+)\n([\s\S]*?)^```$/gm)]
    .map(([, file, source]) => [file, source]));
  expect(Object.keys(recipe).sort()).toEqual(["actions.json", "crons.json", "functions.json", "functions/cleanup.ts", "schema.sql"]);
  const sources = { "index.html": "<main>Bookings</main>", ...recipe };
  const gate = createCapsuleValidator(() => initSqlJs());
  const validation = await gate.validate(sources, { state: "absent" }, { modules: {} });
  expect(validation.errors).toEqual([]);

  const root = await folder(sources);
  await writeFile(path.join(root, "tsconfig.json"), JSON.stringify({ compilerOptions: { strict: true, target: "ES2022" } }));
  const local = await buildLocal(root);
  const browser = await buildProjectInBrowser({ ...project, files: sources });
  for (const artifact of [local.serverArtifact, browser.serverArtifact]) {
    expect(artifact?.manifest.crons?.["weekday-cleanup"]).toEqual({ cron: "0 8 * * 1-5", function: "cleanup" });
    expect(artifact?.manifest.functions.cleanup).toMatchObject({ access: "scheduled", actions: ["holds.expire"] });
  }

  const handler = "functions/cleanup.ts";
  await writeFile(path.join(root, "app", handler), recipe[handler].replace("holds.expire", "holds.reset"));
  await expect(buildLocal(root)).rejects.toThrow(/TS2345.*holds\.reset/);
});

test("editor builds separate ESM bytes and preview never imports server entry", async () => {
  const built = await buildProjectInBrowser(project);
  expect(built.serverArtifact?.bundles.orders).toContain("SERVER_TOP_LEVEL_SENTINEL");
  expect(built.serverArtifact?.bundles.orders).toContain("SERVER_PRIVATE_BYTES");
  expect(built.serverArtifact?.bundles.orders).toMatch(/return \w+\.actions/);
  expect(built.serverArtifact?.bundles.orders).not.toContain('from "konae:actions"');
  expect(JSON.stringify(built.files)).not.toContain("SERVER_PRIVATE_BYTES");
  expect(Object.keys(built.files)).toEqual(["index.html"]);
  const preview = await compileProjectInBrowser({ ...project, files: { ...files, "app.js": 'document.title = "client";' } });
  expect(preview.script).not.toContain("SERVER_PRIVATE_BYTES");
  const scheduled = await buildProjectInBrowser({ ...project, modules: { functions: { on: false } }, files: { ...files, ...cronFiles } });
  expect(scheduled.serverArtifact?.manifest.crons).toEqual(crons);
  expect(Object.keys(scheduled.files)).toEqual(["index.html"]);
});

test("local and refreshed folder builds validate candidate server bundles", async () => {
  const root = await folder();
  for (const [file, contents] of Object.entries(cronFiles)) await writeFile(path.join(root, "app", file), contents);
  const settingsPath = path.join(root, "konae.json");
  const settings = JSON.parse(await readFile(settingsPath, "utf8"));
  settings.modules.functions.on = false;
  await writeFile(settingsPath, JSON.stringify(settings));
  const local = await buildLocal(root);
  expect(local.serverArtifact?.manifest.crons).toEqual(crons);
  expect(local.serverArtifact?.bundles.orders).toContain("SERVER_TOP_LEVEL_SENTINEL");
  expect(await readFile(path.join(root, "server/orders.mjs"), "utf8")).toContain("SERVER_PRIVATE_BYTES");
  expect(await readFile(path.join(root, "server/orders.mjs"), "utf8")).toMatch(/return \w+\.actions/);
  expect(JSON.stringify(local.artifact.files)).not.toContain("SERVER_PRIVATE_BYTES");
  const generated = generatedFiles({ settings: { id: project.id, name: project.name, slug: project.slug, visibility: "public", kernel: "0.12.1", manifest: {}, modules: project.modules }, actionsSource: '{"version":1,"actions":{}}', schemaSource: "", functionsSource: source, runtime: "", staticArtifact: await readFile("src/lib/static-artifact.js", "utf8"), localBuilder: await readFile("src/lib/local-builder.js", "utf8"), typecheckApp: await readFile("src/lib/typecheck-app.mjs", "utf8"), nodeCompat: await readFile("src/lib/node-compat.js", "utf8"), nodeCompatProviders: await readFile("src/lib/node-compat-providers.js", "utf8"), parserSource: await readFile("node_modules/@babel/parser/lib/index.js", "utf8"), parserLicense: await readFile("node_modules/@babel/parser/LICENSE", "utf8") });
  const generatedBuilder = generated.find((entry) => entry.path === "scripts/local-builder.mjs")?.contents as string;
  for (const entry of generated) { await mkdir(path.dirname(path.join(root, entry.path)), { recursive: true }); await writeFile(path.join(root, entry.path), entry.contents); }
  expect(generated.find((entry) => entry.path === "scripts/build.mjs")?.contents).toContain("babel-parser.cjs");
  expect(generated.some((entry) => entry.path === "scripts/babel-parser.cjs")).toBe(true);
  expect(generated.some((entry) => entry.path === "scripts/BABEL-PARSER-LICENSE")).toBe(true);
  await mkdir(path.join(root, "node_modules"));
  await symlink(path.resolve("node_modules/esbuild"), path.join(root, "node_modules/esbuild"));
  await symlink(path.resolve("node_modules/typescript"), path.join(root, "node_modules/typescript"));
  await writeFile(path.join(root, "app/functions/orders.ts"), '// @ts-ignore Node compatibility is covered by the bundler test below.\nimport { EventEmitter } from "node:events"; export const handle = () => new Response(String(new EventEmitter().listenerCount("ready")));');
  const process = Bun.spawn(["node", "scripts/build.mjs"], { cwd: root, stdout: "pipe", stderr: "pipe" });
  const stderr = await new Response(process.stderr).text();
  expect({ exitCode: await process.exited, stderr }).toEqual({ exitCode: 0, stderr: "" });
  expect(await readFile(path.join(root, "server/orders.mjs"), "utf8")).toContain("listenerCount");
  const published = JSON.parse(await readFile(path.join(root, "server/manifest.json"), "utf8"));
  expect(published.manifest.crons).toEqual(crons);
  expect(existsSync(path.join(root, "dist/crons.json"))).toBe(false);
  expect(await readFile(path.join(root, "app/package-lock.json"), "utf8")).toBe(files["package-lock.json"]);

  await writeFile(path.join(root, "scripts/local-builder.mjs"), `export async function buildStandardPages() { return { files: { "index.html": "<main>Orders</main>" } }; }
export async function bundleFunctions(app, manifest) { return { version: 1, abi: "konae-functions/1", manifest, bundles: { orders: 'if (false) import("dep"); export const handle = () => null;' } }; }
`);
  const malformed = Bun.spawn(["node", "scripts/build.mjs"], { cwd: root, stdout: "pipe", stderr: "pipe" });
  const [malformedCode, malformedError] = await Promise.all([malformed.exited, new Response(malformed.stderr).text()]);
  expect(malformedCode).not.toBe(0);
  expect(malformedError).toContain("Function orders bundle must be a self-contained ESM module exporting handle.");
  expect(await readFile(path.join(root, "server/orders.mjs"), "utf8")).toContain("listenerCount");
  await writeFile(path.join(root, "scripts/local-builder.mjs"), generatedBuilder);

  await writeFile(path.join(root, "app/functions/orders.ts"), "export default () => null;");
  const invalid = Bun.spawn(["node", "scripts/build.mjs"], { cwd: root, stdout: "pipe", stderr: "pipe" });
  const [code, error] = await Promise.all([invalid.exited, new Response(invalid.stderr).text()]);
  expect(code).not.toBe(0);
  expect(error).toContain("Function orders bundle must be a self-contained ESM module exporting handle.");
  expect(await readFile(path.join(root, "server/orders.mjs"), "utf8")).toContain("listenerCount");
});

test("CLI and folder builds check imports of a declared Function without relying on tsconfig includes", async () => {
  const root = await folder();
  const helper = path.join(root, "app/functions/score.ts");
  await writeFile(path.join(root, "app/functions/orders.ts"), 'import { score } from "./score.ts"; export const handle = () => new Response(String(score));');
  await writeFile(helper, "export const score: number = 'wrong';");
  await expect(buildLocal(root)).rejects.toThrow("TS2322");

  await writeFile(helper, "export const score: number = 42;");
  const output = path.join(root, "export");
  await exportLocal(root, output);
  await symlink(path.resolve("node_modules"), path.join(output, "node_modules"));
  await rm(path.join(output, "tsconfig.json"));
  const build = async () => {
    const run = Bun.spawn(["node", "scripts/build.mjs"], { cwd: output, stdout: "pipe", stderr: "pipe" });
    const [code, stderr] = await Promise.all([run.exited, new Response(run.stderr).text()]);
    return { code, stderr };
  };
  expect(await build()).toEqual({ code: 0, stderr: "" });
  await writeFile(path.join(output, "app/functions/score.ts"), "export const score: number = 'wrong';");
  const missingConfig = await build();
  expect(missingConfig.code).toBe(1);
  expect(missingConfig.stderr).toContain("TS2322");

  await writeFile(path.join(output, "tsconfig.json"), JSON.stringify({ include: ["app/src"] }));
  const narrowConfig = await build();
  expect(narrowConfig.code).toBe(1);
  expect(narrowConfig.stderr).toContain("TS2322");
});

test("all builders accept the canonical type and the legacy helper and preserve a Files grant", async () => {
  const root = await folder();
  const manifest = JSON.parse(source);
  manifest.functions.orders.operations = ["files.open"];
  await writeFile(path.join(root, "app/functions.json"), JSON.stringify(manifest));
  const settings = JSON.parse(await readFile(path.join(root, "konae.json"), "utf8"));
  settings.modules.files = { on: true };
  await writeFile(path.join(root, "konae.json"), JSON.stringify(settings));
  const handler = `
    import type { FunctionContext } from "konae:functions";
    import { actions, type FunctionContext as LegacyContext } from "konae:actions";
    export async function handle(request: Request, ctx: FunctionContext<"orders">) {
      const legacy: LegacyContext<"orders"> = ctx;
      const file = await legacy.files.open(new URL(request.url).searchParams.get("id") ?? "");
      if (!file) return new Response(null, { status: 404 });
      return Response.json({ id: file.id, sameActions: actions(legacy) === ctx.actions });
    }
  `;
  await writeFile(path.join(root, "app/functions/orders.ts"), handler);

  const local = await buildLocal(root);
  const browser = await buildProjectInBrowser({ ...project, modules: settings.modules, files: {
...files, "functions.json": JSON.stringify(manifest), "functions/orders.ts": handler } });
  for (const artifact of [local.serverArtifact, browser.serverArtifact]) {
    expect(artifact?.manifest.functions.orders.operations).toEqual(["files.open"]);
    expect(artifact?.bundles.orders).toContain("sameActions");
    expect(artifact?.bundles.orders).not.toContain("konae:functions");
    expect(artifact?.bundles.orders).not.toContain("konae:actions");
  }

  const output = path.join(root, "export");
  await exportLocal(root, output);
  await symlink(path.resolve("node_modules"), path.join(output, "node_modules"));
  const build = async () => {
    const process = Bun.spawn(["node", "scripts/build.mjs"], { cwd: output, stdout: "pipe", stderr: "pipe" });
    const [code, stderr] = await Promise.all([process.exited, new Response(process.stderr).text()]);
    return { code, stderr };
  };
  expect(await build()).toEqual({ code: 0, stderr: "" });
  const serverManifest = path.join(output, "server/manifest.json");
  const published = await readFile(serverManifest, "utf8");
  expect(JSON.parse(published)).toMatchObject({
    version: 1, abi: "konae-functions/1", manifest: { functions: { orders: { operations: ["files.open"] } } } });

  const unauthorized = handler.replace("const file = await legacy.files.open", "const file = await legacy.files.save");
  await writeFile(path.join(output, "app/functions/orders.ts"), unauthorized);
  const denied = await build();
  expect(denied.code).toBe(1);
  expect(denied.stderr).toContain("Property 'save' does not exist");
  await writeFile(path.join(output, "app/functions/orders.ts"), handler);

  settings.modules.files.on = false;
  await writeFile(path.join(output, "konae.json"), JSON.stringify(settings));
  const disabled = await build();
  expect(disabled.code).not.toBe(0);
  expect(disabled.stderr).toContain("Module functions requires files, which is off. Turn files on first.");
  expect(await readFile(serverManifest, "utf8")).toBe(published);
});

test("the browser, CLI and exported folder build the same typed Function client", async () => {
  const root = await folder();
  const declaration = JSON.parse(source);
  const orders = declaration.functions.orders;
  orders.methods = ["GET", "POST"];
  orders.client = { method: "POST", input: { id: "string" }, responses: { 200: { path: "string", fileId: "string" }, 204: null } };
  const functions = JSON.stringify(declaration);
  const entry = '<main id="app"></main>';
  const page = `
    async function scan() {
      const result = await miniapp.functions.call("orders", { id: "document" }, { idempotencyKey: "document-scan" });
      return result.status === 200 ? result.data.path + result.data.fileId : "No text";
    }
    void scan();
  `;
  const frontend = { "functions.json": functions, "index.html": entry, "src/main.ts": page };
  await mkdir(path.join(root, "app/src"));
  for (const [file, contents] of Object.entries(frontend)) await writeFile(path.join(root, "app", file), contents);

  const local = await buildLocal(root);
  const browser = await buildProjectInBrowser({ ...project, files: { ...files, ...frontend } });
  expect(browser.serverArtifact?.manifest).toEqual(local.serverArtifact?.manifest);
  for (const artifact of [local.artifact, browser]) {
    expect(artifact.files["index.html"]).toContain('"orders":{"mount":"/api/orders","method":"POST"');
  }

  const output = path.join(root, "export");
  await exportLocal(root, output);
  await symlink(path.resolve("node_modules"), path.join(output, "node_modules"));
  const build = async () => {
    const child = Bun.spawn(["node", "scripts/build.mjs"], { cwd: output, stdout: "pipe", stderr: "pipe" });
    const [code, stderr] = await Promise.all([child.exited, new Response(child.stderr).text()]);
    return { code, stderr };
  };
  expect(await build()).toEqual({ code: 0, stderr: "" });
  expect(await readFile(path.join(output, "dist/index.html"), "utf8")).toContain('"orders":{"mount":"/api/orders","method":"POST"');

  const invalid = page.replace('{ id: "document" }', '{ documentId: "document" }')
    .replace('result.status === 200 ? result.data.path + result.data.fileId : "No text"', "result.data.path");
  await writeFile(path.join(root, "app/src/main.ts"), invalid);
  await expect(buildLocal(root)).rejects.toThrow(/TS2353[\s\S]*TS2339/);
  await writeFile(path.join(output, "app/src/main.ts"), invalid);
  const refusal = await build();
  expect(refusal.code).toBe(1);
  expect(refusal.stderr).toMatch(/TS2353[\s\S]*TS2339/);

  await writeFile(path.join(output, "app/src/main.ts"), page);
  orders.client.responses[200] = { title: "string", fileId: "string" };
  await writeFile(path.join(output, "app/functions.json"), JSON.stringify(declaration));
  const changed = await build();
  expect(changed.code).toBe(1);
  expect(changed.stderr).toContain("Property 'path' does not exist");
  expect(await readFile(path.join(output, "function-client.d.ts"), "utf8")).toContain('"title": string');
});

test("browser entries cannot import server sources", async () => {
  const frontend = { ...project, files: {
    ...files,
    "index.html": '<!doctype html><script type="module" src="./app.js"></script>',
    "app.js": 'import { handle } from "./functions/orders.ts"; console.log(handle);' } };
  await expect(compileProjectInBrowser(frontend)).rejects.toThrow("Server function sources cannot be imported by a browser entry.");
  const root = await folder();
  await writeFile(path.join(root, "app/app.js"), frontend.files["app.js"]);
  await expect(bundleModule(path.join(root, "app"), "app.js")).rejects.toThrow("Server function sources cannot be imported by a browser entry.");
});

test("bundler refuses non-self-contained exports and host imports", async () => {
  const root = await folder();
  const entry = path.join(root, "app/functions/orders.ts");
  for (const code of ['export default () => new Response("bad");', 'import {readFile} from "node:fs"; export const handle = readFile;', 'export const handle = () => import(globalThis.location);', 'export const handle = () => require(globalThis.location);']) {
    await writeFile(entry, code);
    await expect(bundleFunctions(path.join(root, "app"), parseFunctions(source))).rejects.toThrow();
  }
});

test("both builders keep same-named files separate and reuse a shared Function entry", async () => {
  const root = await folder();
  const app = path.join(root, "app");
  const declarations = JSON.stringify({ version: 1, functions: {
    first: { entry: "functions/a/index.ts", access: "scheduled" },
    second: { entry: "functions/b/index.ts", access: "scheduled" },
    third: { entry: "functions/a/index.ts", access: "scheduled" },
  } });
  const manifest = parseFunctions(declarations);
  const sources = {
    "functions/a/index.ts": 'export const handle = () => new Response("ONLY_A");',
    "functions/b/index.ts": 'export const handle = () => new Response("ONLY_B");',
    "functions/b/extra.css": "body { color: red }",
  };
  for (const [file, contents] of Object.entries(sources)) {
    await mkdir(path.dirname(path.join(app, file)), { recursive: true });
    await writeFile(path.join(app, file), contents);
  }
  const browser = () => buildProjectInBrowser({ ...project, files: { ...files, ...sources, "functions.json": declarations } });
  for (const { bundles } of [await bundleFunctions(app, manifest), (await browser()).serverArtifact!]) {
    expect(bundles.first).toContain("ONLY_A");
    expect(bundles.first).not.toContain("ONLY_B");
    expect(bundles.second).toContain("ONLY_B");
    expect(bundles.second).not.toContain("ONLY_A");
    expect(bundles.third).toBe(bundles.first);
  }

  const failure = { code: "function.bundle-contract", message: "Function second bundle must be a self-contained ESM module exporting handle." };
  for (const code of ['export const other = 1;', 'import "./extra.css"; export const handle = () => null;']) {
    sources["functions/b/index.ts"] = code;
    await writeFile(path.join(app, "functions/b/index.ts"), code);
    await expect(browser()).rejects.toMatchObject(failure);
    await expect(bundleFunctions(app, manifest)).rejects.toThrow(failure);
  }
});

test("both builders use the artifact contract refusal without handle", async () => {
  const root = await folder();
  const noHandle = "export default () => null;";
  await writeFile(path.join(root, "app/functions/orders.ts"), noHandle);
  const refusal = { code: "function.bundle-contract", message: "Function orders bundle must be a self-contained ESM module exporting handle." };
  await expect(bundleFunctions(path.join(root, "app"), parseFunctions(source))).rejects.toThrow(refusal);
  await expect(buildProjectInBrowser({ ...project, files: { ...files, "functions/orders.ts": noHandle } })).rejects.toMatchObject(refusal);
});

test("editor and CLI match the shared Node module source cases", async () => {
  const cases = JSON.parse(await readFile("kernel-rs/kernel/src/functions-node-module-cases.json", "utf8")) as { name: string; source: string; helper?: string; module?: string; unreferenced?: boolean }[];
  for (const [index, item] of cases.entries()) {
    const entry = `functions/case-${index}.ts`;
    const files: Record<string, string> = item.unreferenced
      ? { [entry]: 'export const handle = () => null;', "functions/unreferenced.js": item.source }
      : { [entry]: item.source, ...(item.helper ? { "functions/helper.js": item.helper } : {}) };
    const manifest = parseFunctions(JSON.stringify({ version: 1, functions: { test: { entry, mount: "/api/test", methods: ["GET"], access: "anonymous" } } }));
    if (item.module) {
      expect(() => validateFunctionSources(manifest, files)).toThrow({ code: "function.node-module-unsupported", message: `Server functions cannot import the Node.js module node:${item.module}.` });
    } else {
      expect(() => validateFunctionSources(manifest, files)).not.toThrow();
      if (!item.unreferenced) expect(nodeModuleFromSource(item.source)).toBeUndefined();
    }
  }
});

test("the Server Artifact contract refuses unsupported imports before bundle shape checks", () => {
  const manifest = parseFunctions(source);
  const refusal = { code: "function.node-module-unsupported", message: "Server functions cannot import the Node.js module node:fs." };
  expect(() => validateServerArtifact(manifest, { version: 1, abi: "konae-functions/1", manifest, bundles: { orders: 'import fs from "node:fs"; export const handle = () => fs;' } })).toThrow(refusal);
  expect(() => validateServerArtifact(manifest, { version: 1, abi: "konae-functions/1", manifest, bundles: { orders: 'const text = "node:fs"; export const handle = () => text;' } })).not.toThrow();
});

test("the Node resolver refuses esm.sh Node modules and unsupported built-in subpaths", async () => {
  const refusal = { code: "function.node-module-unsupported", message: "Server functions cannot import the Node.js module node:fs." };
  await expect(esbuild.build({ entryPoints: ["entry"], bundle: true, write: false, plugins: [nodeCompatPlugin(), { name: "cdn-importer", setup(build) {
    build.onResolve({ filter: /^entry$/ }, () => ({ path: "https://esm.sh/example@1.0.0", namespace: "cdn" }));
    build.onLoad({ filter: /.*/, namespace: "cdn" }, () => ({ contents: 'import fs from "/node/fs.mjs"; export const handle = () => fs;', loader: "js" }));
  } }] })).rejects.toMatchObject({ errors: [expect.objectContaining({ detail: refusal })] });
  const root = await folder();
  await writeFile(path.join(root, "app/functions/orders.ts"), 'import path from "node:path/win32"; export const handle = path;');
  await expect(bundleFunctions(path.join(root, "app"), parseFunctions(source))).rejects.toThrow({ code: "function.node-module-unsupported", message: "Server functions cannot import the Node.js module node:path/win32." });
});

test("both builders preserve aliased handle and extra exports", async () => {
  const root = await folder();
  const source = "const run = () => new Response('ok'); const stop = () => {}; export { run as handle, stop as shutdown }; export const extra = 1;";
  await writeFile(path.join(root, "app/functions/orders.ts"), source);
  const local = await buildLocal(root);
  expect(local.serverArtifact?.bundles.orders).toMatch(/export\s*\{[^}]*handle/);
  const browser = await buildProjectInBrowser({ ...project, files: { ...files, "functions/orders.ts": source } });
  expect(browser.serverArtifact?.bundles.orders).toMatch(/export\s*\{[^}]*handle/);
});

test("Hono is bundled into one ESM file without evaluation", async () => {
  const honoModules = path.resolve("node_modules");
  const root = await folder();
  const hono = JSON.parse(await readFile(path.join(honoModules, "hono/package.json"), "utf8"));
  await writeFile(path.join(root, "app/package.json"), JSON.stringify({ dependencies: { hono: hono.version } }));
  await symlink(honoModules, path.join(root, "app/node_modules"));
  await writeFile(path.join(root, "app/functions/orders.ts"), 'import { Hono } from "hono"; throw Error("HONO_TOP_LEVEL_SENTINEL"); const app = new Hono(); app.get("/api/orders", c => c.text("ok")); export const handle = (request, context) => app.fetch(request, context);');
  const built = await bundleFunctions(path.join(root, "app"), parseFunctions(source));
  expect(built.bundles.orders).toContain("HONO_TOP_LEVEL_SENTINEL");
  expect(built.bundles.orders).not.toMatch(/(?:^|;)import[ (]/);
  expect(Object.keys(built.bundles)).toEqual(["orders"]);
});

test("CLI export keeps a published server bundle when the editable entry was removed", async () => {
  const root = await folder();
  const built = await buildLocal(root);
  const settingsPath = path.join(root, "konae.json");
  const settings = JSON.parse(await readFile(settingsPath, "utf8"));
  settings.released = { server: JSON.parse(await readFile(path.join(root, "server/manifest.json"), "utf8")) };
  await writeFile(settingsPath, JSON.stringify(settings));
  await rm(path.join(root, ".konae"), { recursive: true, force: true });
  await rm(path.join(root, "app/functions/orders.ts"));
  await writeFile(path.join(root, "app/functions.json"), '{"version":1,"functions":{}}');
  const output = path.join(root, "export");
  await exportLocal(root, output);
  expect(await readFile(path.join(output, "server/orders.mjs"), "utf8")).toBe(built.serverArtifact.bundles.orders);
  expect(await readFile(path.join(output, "app/functions.json"), "utf8")).toBe('{"version":1,"functions":{}}');
  expect(JSON.parse(await readFile(path.join(output, "konae.json"), "utf8")).released).toEqual(settings.released);
});

test("a browser stylesheet cannot embed server source as a data URL", async () => {
  const frontend = { ...project, files: {
    ...files,
    "index.html": "<main>Public</main>",
    "app.js": 'import "./client.css";', "client.css": 'body { background: url("./functions/orders.ts"); }' } };
  await expect(compileProjectInBrowser(frontend)).rejects.toThrow("Server function sources cannot be imported by a browser entry.");
});
