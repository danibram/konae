import { expect, spyOn, test } from "bun:test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { parseFunctions, validateServerArtifact } from "../src/kernel/functions";
import ts from "typescript";
import { bunTools } from "./guest-bun";
import { checkPortableTypeConfig } from "./portable-type-config";

const entry = "functions/hello.js";
const manifest = parseFunctions(JSON.stringify({
  version: 1, functions: { hello: { entry, access: "anonymous", methods: ["GET"], mount: "/api/hello" } },
}));

async function bundle(code: string, extra: Record<string, string> = {}) {
  const app = await mkdtemp(path.join(tmpdir(), "konae-guest-bun-"));
  try {
    const files = { ...extra, [entry]: code, "functions/value.js": 'export const value = "from-local-module";' };
    for (const [file, text] of Object.entries(files)) {
      await mkdir(path.dirname(path.join(app, file)), { recursive: true });
      await writeFile(path.join(app, file), text);
    }
    const artifact = await bunTools({ files }).bundleFunctions!(app, manifest, null, false, undefined, undefined);
    return validateServerArtifact(manifest, artifact)!.bundles.hello;
  } finally {
    await rm(app, { recursive: true, force: true });
  }
}

test("the guest bundles relative Function imports without executing the entry", async () => {
  const script = await bundle('import { value } from "./value.js"; throw Error("not executed"); export function handle() { return new Response(value); }');
  expect(script).toContain("from-local-module");
  expect(script).not.toContain("./value.js");
});

test("the guest preserves the Konae actions adapter and refuses host modules", async () => {
  const script = await bundle('import { actions } from "konae:actions"; export function handle(req, ctx) { return actions(ctx); }');
  expect(script).toContain(".actions");
  expect(script).not.toContain("konae:actions");
  await expect(bundle('import { readFile } from "node:fs"; export const handle = readFile;'))
    .rejects.toThrow("Server functions cannot import the Node.js module node:fs.");
});

test("the guest rejects a computed require before Bun can turn it into a runtime error", async () => {
  await expect(bundle("export const handle = () => require(globalThis.location);")).rejects.toThrow("literal module name");
});

test("injected Node globals use the same providers as explicit Function imports", async () => {
  const script = await bundle(`
    import { Buffer as Imported } from "node:buffer";
    export function handle() {
      const shadow = (Buffer) => Buffer;
      return [Buffer === Imported, Buffer.from("ok").toString(), global === globalThis,
        process.env.NODE_ENV, shadow("local")];
    }`);
  expect(await execute(script)).toEqual([true, "ok", true, undefined, "local"]);
});

async function execute(script: string) {
  const root = await mkdtemp(path.join(tmpdir(), "konae-guest-output-"));
  const file = path.join(root, "handler.mjs");
  try {
    await writeFile(file, script);
    return (await import(file)).handle();
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

test("a Function can import a declared CommonJS package but cannot import its private dependency directly", async () => {
  const files = {
    "package.json": '{"dependencies":{"sample":"1.0.0"}}',
    "node_modules/sample/package.json": '{"main":"index.js"}',
    "node_modules/sample/index.js": 'module.exports = () => [Buffer.from(require("helper")).toString(), process.env.NODE_ENV];',
    "node_modules/helper/index.js": 'module.exports = "ok";',
  };
  const script = await bundle('import sample from "sample"; export const handle = () => sample();', files);
  expect(await execute(script)).toEqual(["ok", "production"]);
  await expect(bundle('import value from "helper"; export const handle = () => value;', files))
    .rejects.toThrow("helper is not in app/package.json dependencies.");
});

const declared = {
  "package.json": '{"dependencies":{"sample":"1.0.0"}}',
  "node_modules/sample/package.json": '{"main":"index.js"}',
};
const useSample = 'import sample from "sample"; export const handle = () => sample;';

test("a CommonJS package that mentions Node globals keeps its top-level this", async () => {
  const script = await bundle(useSample, { ...declared,
    "node_modules/sample/index.js": '(function (root) { root.found = [typeof process, typeof Buffer]; }).call(this, this); exports.a = 1;' });
  expect(await execute(script)).toEqual({ found: ["object", "function"], a: 1 });
});

test("a bundled package can call its own local require with a computed name", async () => {
  const local = 'module.exports = (function (modules) { function require(id) { var m = { exports: {} }; modules[id](m); return m.exports; } var entry = 0; return require(entry); })([function (m) { m.exports = "ok"; }]);';
  expect(await execute(await bundle(useSample, { ...declared, "node_modules/sample/index.js": local }))).toBe("ok");
  await expect(bundle(useSample, { ...declared,
    "node_modules/sample/index.js": "function other(require) { return require(1); } module.exports = () => require(globalThis.name);" }))
    .rejects.toThrow("literal module name");
});

test("a CommonJS package that declares its own top-level require still gets Node globals", async () => {
  const script = await bundle(useSample, { ...declared,
    "node_modules/sample/index.js": "var require; module.exports = [typeof process, typeof Buffer, typeof require];" });
  expect(await execute(script)).toEqual(["object", "function", "undefined"]);
});

async function page(code: string, extra: Record<string, string> = {}) {
  const app = await mkdtemp(path.join(tmpdir(), "konae-guest-page-"));
  try {
    const files = { ...extra, "app.js": code };
    for (const [file, text] of Object.entries(files)) {
      await mkdir(path.dirname(path.join(app, file)), { recursive: true });
      await writeFile(path.join(app, file), text);
    }
    let script = "";
    await bunTools({ files }).buildStandardPages!({ app, tsconfig: files["tsconfig.json"] && path.join(app, "tsconfig.json"),
      assembleStaticArtifact: async ({ bundle }: { bundle(entry: string): Promise<{ script: string }> }) => { script = (await bundle("app.js")).script; },
    } as never);
    const file = path.join(app, "page.mjs");
    // A browser has no require, but the test runner does.
    await writeFile(file, "const require = undefined;\n" + script);
    return (await import(file)).value;
  } finally {
    await rm(app, { recursive: true, force: true });
  }
}

test("a page that imports a Node module fails the build", async () => {
  await expect(page('import { readFileSync } from "fs"; export const value = readFileSync("x");')).rejects.toThrow("app.js cannot import the Node.js module node:fs in a page.");
  await expect(page('import path from "node:path"; export const value = path.join("a", "b");')).rejects.toThrow("app.js cannot import the Node.js module node:path in a page.");
  await expect(page('import value from "sample"; export { value };', { ...declared, "node_modules/sample/index.js": 'exports.read = require("fs").readFileSync;' }))
    .rejects.toThrow("node_modules/sample/index.js cannot import the Node.js module node:fs in a page.");
  await expect(page('import value from "sample"; export { value };', { ...declared, "node_modules/sample/index.js": 'module.exports = require("fs");' }))
    .rejects.toThrow("sample cannot import the Node.js module node:fs in a page.");
});

test.skipIf(Bun.semver.order(Bun.version, "1.5.0") < 0)("a page keeps the npm package, browser replacement and fallback that its sources name", async () => {
  expect(await page('import value from "events"; export { value };', {
    "node_modules/events/package.json": '{"main":"events.js"}', "node_modules/events/events.js": 'module.exports = "from npm";' })).toBe("from npm");
  expect(await page('import value from "sample"; export { value };', { ...declared,
    "node_modules/sample/package.json": '{"main":"index.js","browser":{"fs":false}}',
    "node_modules/sample/index.js": 'module.exports = Object.keys(require("fs"));' })).toEqual([]);
  expect(await page('import value from "sample"; export { value };', { ...declared,
    "node_modules/sample/package.json": '{"main":"index.js","browser":{"fs":false}}',
    "node_modules/sample/index.js": 'module.exports = require("fs");' })).toEqual({});
  expect(await page('import value from "sample"; export { value };', { ...declared,
    "node_modules/sample/package.json": '{"main":"index.js","browser":{"fs":"./browser.js"}}',
    "node_modules/sample/browser.js": 'module.exports = "browser file";',
    "node_modules/sample/index.js": 'module.exports = require("fs");' })).toBe("browser file");
  const processPackage = { "node_modules/process/index.js": "module.exports = global.process;", "node_modules/process/browser.js": 'module.exports = "browser build";' };
  for (const manifest of ['{"main":"./index.js","browser":"./browser.js"}', '{"main":"./index.js","browser":{"./index.js":"./browser.js"}}', '{"exports":{"browser":"./browser.js","default":"./index.js"}}']) {
    expect(await page('import value from "process"; export { value };', { ...processPackage, "node_modules/process/package.json": manifest })).toBe("browser build");
  }
  expect(await page('import { value } from "constants/routes"; export { value };', {
    "tsconfig.json": '{"compilerOptions":{"paths":{"*":["./src/*"]}}}', "src/constants/routes.js": 'export const value = "own file";' })).toBe("own file");
  expect(await page('let found = "fallback"; try { found = require("fs"); } catch {} export const value = found;')).toBe("fallback");
});

test("CSS emitted next to a Function fails the single-module contract", async () => {
  await expect(bundle('import "./style.css"; export const handle = () => null;', { "functions/style.css": "body{color:red}" }))
    .rejects.toThrow("Function hello bundle must be a self-contained ESM module exporting handle.");
});

test.skipIf(Bun.semver.order(Bun.version, "1.5.0") < 0)("a Function cannot depend on an emitted asset missing from the Server Artifact", async () => {
  await expect(bundle('import file from "./logo.png"; export const handle = () => file;', { "functions/logo.png": "logo" }))
    .rejects.toThrow("Function hello bundle must be a self-contained ESM module exporting handle.");
});

test.skipIf(Bun.semver.order(Bun.version, "1.5.0") < 0)("a page follows the exports of a package named like a Node module", async () => {
  const files = (exports: object) => ({
    "node_modules/util/package.json": JSON.stringify({ exports }),
    "node_modules/util/lib/text.js": 'export const value = "subpath";', "node_modules/util/lib/private/text.js": 'export const value = "private";' });
  const read = (name: string) => `import { value } from "${name}"; export { value };`;
  expect(await page(read("util/text"), files({ "./*": "./lib/*.js" }))).toBe("subpath");
  await expect(page(read("util/private/text"), files({ "./*": "./lib/*.js", "./private/*": null }))).rejects.toThrow("util/private/text is not exported");
  await expect(page(read("util/text"), files({ "./*": { browser: null, default: "./lib/*.js" } }))).rejects.toThrow("util/text is not exported");
  await expect(page(read("util/text"), files({ ".": "./lib/text.js" }))).rejects.toThrow("util/text is not exported");
});

async function typeCheck(files: Record<string, string | object>, entries: string[] = []) {
  const work = await mkdtemp(path.join(tmpdir(), "konae-guest-types-"));
  try {
    const source = { files: Object.fromEntries(Object.entries(files).map(([file, value]) =>
      [file, typeof value === "string" ? value : JSON.stringify(value)])) };
    for (const [file, text] of Object.entries(source.files)) {
      await mkdir(path.dirname(path.join(work, "app", file)), { recursive: true });
      await writeFile(path.join(work, "app", file), text);
    }
    await bunTools(source, checkPortableTypeConfig(ts, source)).checkGuestTypes!(work, entries);
  } finally {
    await rm(work, { recursive: true, force: true });
  }
}

test("the guest refuses a silent type checker failure", async () => {
  const failed = Bun.spawn([process.execPath, "-e", "process.exit(17)"], { stdout: "pipe", stderr: "pipe" });
  const spawn = spyOn(Bun, "spawn").mockReturnValueOnce(failed);
  try {
    await expect(typeCheck({ "src/main.ts": "export const count = 1;" })).rejects.toThrow("bun check exited with code 17");
  } finally {
    spawn.mockRestore();
  }
});

const options = { target: "ES2022", module: "ESNext", moduleResolution: "bundler", strict: true };
const wrong = 'export const count: number = "wrong";';

test.skipIf(Bun.semver.order(Bun.version, "1.5.0") < 0)("the guest checks every project of a Vite TypeScript layout", async () => {
  const files = {
    "tsconfig.json": { files: [], references: [{ path: "./tsconfig.app.json" }, { path: "./tsconfig.node.json" }] },
    "tsconfig.app.json": { compilerOptions: { ...options, noEmit: true, tsBuildInfoFile: "./node_modules/.tmp/tsconfig.app.tsbuildinfo" }, include: ["src"] },
    "tsconfig.node.json": { compilerOptions: { ...options, noEmit: true, tsBuildInfoFile: "./node_modules/.tmp/tsconfig.node.tsbuildinfo" }, include: ["vite.config.ts"] },
    "src/main.ts": "export const count: number = 1;", "vite.config.ts": "export default {};",
  };
  await typeCheck(files);
  await expect(typeCheck({ ...files, "src/main.ts": wrong, "vite.config.ts": wrong })).rejects.toThrow(/main\.ts.*TS2322[^]*vite\.config\.ts.*TS2322/);
  await expect(typeCheck({ ...files, "functions/hello.ts": wrong }, ["functions/hello.ts"])).rejects.toThrow(/hello\.ts.*TS2322/);
});

test.skipIf(Bun.semver.order(Bun.version, "1.5.0") < 0)("a strict project reads the declarations of a referenced project that is not strict", async () => {
  await typeCheck({
    "tsconfig.json": { compilerOptions: options, files: ["src/main.ts"], references: [{ path: "./lib" }] },
    "lib/tsconfig.json": { compilerOptions: { ...options, strict: false, composite: true, outDir: "output" }, files: ["model.ts"] },
    "lib/model.ts": "export function same(value): number { return value; }",
    "src/main.ts": 'import { same } from "../lib/model"; export const count: number = same(1);',
  });
});

test.skipIf(Bun.semver.order(Bun.version, "1.5.0") < 0)("the guest still checks a project that names an option TypeScript 7 removed", async () => {
  const removed = [{ moduleResolution: "node" }, { moduleResolution: "classic", module: "amd" }, { target: "ES5" }, { esModuleInterop: false },
    { allowSyntheticDefaultImports: false }, { alwaysStrict: false }, { downlevelIteration: true }, { outFile: "app.js", module: "system" }];
  await Promise.all(removed.map(async compilerOptions => {
    const files = { "tsconfig.json": { compilerOptions, files: ["main.ts"] } };
    await typeCheck({ ...files, "main.ts": "export const count: number = [1].length;" });
    await expect(typeCheck({ ...files, "main.ts": wrong })).rejects.toThrow("TS2322");
  }));
});
