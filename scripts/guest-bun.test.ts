import { expect, test } from "bun:test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { parseFunctions, validateServerArtifact } from "../src/kernel/functions";
import { bunTools } from "./guest-bun";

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

test("CSS emitted next to a Function fails the single-module contract", async () => {
  await expect(bundle('import "./style.css"; export const handle = () => null;', { "functions/style.css": "body{color:red}" }))
    .rejects.toThrow("Function hello bundle must be a self-contained ESM module exporting handle.");
});

test.skipIf(Bun.semver.order(Bun.version, "1.5.0") < 0)("a Function cannot depend on an emitted asset missing from the Server Artifact", async () => {
  await expect(bundle('import file from "./logo.png"; export const handle = () => file;', { "functions/logo.png": "logo" }))
    .rejects.toThrow("Function hello bundle must be a self-contained ESM module exporting handle.");
});
