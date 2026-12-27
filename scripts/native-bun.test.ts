import { expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rename, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { buildLocal } from "./build-local";
import { readFolderAssets } from "./cli-assets";
import { appBunVersion, nativeBunTools } from "./native-bun";
import { readSourceTree } from "./source-tree";

const resources = async () => readFolderAssets(file => readFile(path.resolve(import.meta.dirname, "..", file), "utf8"));

async function appFolder(files: Record<string, string>, run: (root: string) => Promise<void>) {
  const root = await mkdtemp(path.join(tmpdir(), "konae-native-bun-"));
  try {
    for (const [file, text] of Object.entries(files)) {
      await mkdir(path.dirname(path.join(root, file)), { recursive: true });
      await writeFile(path.join(root, file), text);
    }
    await run(root);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
}

async function develop(root: string) {
  const source = await readSourceTree(path.join(root, "app"));
  return buildLocal(root, { development: true, source }, { resources, tools: await nativeBunTools(root, source) });
}

const old = Bun.semver.order(Bun.version, appBunVersion) < 0;
const sample = {
  "node_modules/sample/package.json": JSON.stringify({ name: "sample", version: "1.0.0", main: "index.js", types: "index.d.ts" }),
  "node_modules/sample/index.js": 'module.exports = "sample in " + process.env.NODE_ENV;',
  "node_modules/sample/index.d.ts": "declare const value: string; export default value;",
};
const page = {
  "app/index.html": "<main></main>",
  "app/package.json": JSON.stringify({ dependencies: { sample: "1.0.0" } }),
  "app/src/main.ts": 'import value from "sample"; document.title = value;',
};
const inApp = Object.fromEntries(Object.entries(sample).map(([file, text]) => ["app/" + file, text]));

test.skipIf(old)("a development build reads the packages installed in the app folder or beside it", async () => {
  for (const packages of [inApp, sample]) {
    await appFolder({ ...page, ...packages }, async root => {
      expect((await develop(root)).artifact.files["index.html"]).toMatch(/sample in .*development/s);
    });
  }
});

test.skipIf(old)("a development build reads a package linked from another folder", async () => {
  await appFolder({ ...page, ...sample, "app/node_modules/.keep": "" }, async root => {
    await rename(path.join(root, "node_modules/sample"), path.join(root, "library"));
    await symlink(path.join(root, "library"), path.join(root, "app/node_modules/sample"));
    expect((await develop(root)).artifact.files["index.html"]).toMatch(/sample in .*development/s);
  });
});

test.skipIf(old)("a legacy root script can add a Function that imports a package", async () => {
  await appFolder({
    ...page, ...sample,
    "package.json": JSON.stringify({ private: true, scripts: { build: "bun page.mjs" }, dependencies: { sample: "1.0.0" } }),
    "konae.json": JSON.stringify({ modules: { actions: { on: true }, functions: { on: true } } }),
    "page.mjs": 'await Bun.write("dist/index.html", "<main>Legacy</main>");',
    "app/functions.json": JSON.stringify({ version: 1, functions: { hello: { entry: "functions/hello.js", mount: "/api/hello", methods: ["GET"], access: "anonymous" } } }),
    "app/functions/hello.js": 'import value from "sample"; export const handle = () => new Response(value);',
  }, async root => {
    expect(String((await develop(root)).entries.find(entry => entry.path === "server/hello.mjs")?.contents)).toContain("sample in ");
  });
});

test.skipIf(old)("a type check reads installed declarations of globals", async () => {
  const globals = { "node_modules/@types/sample-globals/package.json": '{"name":"@types/sample-globals","version":"1.0.0","types":"index.d.ts"}', "node_modules/@types/sample-globals/index.d.ts": "declare const SAMPLE: string;" };
  const main = { ...page, "app/src/main.ts": "document.title = SAMPLE;" };
  const config = { "app/tsconfig.json": JSON.stringify({ compilerOptions: { target: "ES2022", module: "ESNext", moduleResolution: "Bundler" }, include: ["src"] }) };
  await appFolder({ ...main, ...globals }, async root => { await develop(root); });
  const nested = Object.fromEntries(Object.entries(globals).map(([file, text]) => ["app/" + file, text]));
  await appFolder({ ...main, ...nested }, async root => { await develop(root); });
  await appFolder({ ...main, ...nested, ...config }, async root => { await develop(root); });
  const inWorkspace = Object.fromEntries(Object.entries({ ...page, "app/src/main.ts": "document.title = SAMPLE;" }).map(([file, text]) => ["packages/main/" + file, text]));
  await appFolder({ ...inWorkspace, ...globals }, async root => { await develop(path.join(root, "packages/main")); });
});

test.skipIf(old)("a development build names the file of a type error", async () => {
  await appFolder({ ...page, ...inApp, "app/src/wrong.ts": 'export const count: number = "wrong";' }, async root => {
    await expect(develop(root)).rejects.toThrow(/^app\/src\/wrong\.ts\(1,14\): error TS2322/m);
  });
});

test.skipIf(old)("a development build keeps the root tsconfig.json of a folder that has its own", async () => {
  const config = JSON.stringify({ compilerOptions: { target: "ES2022", module: "ESNext", moduleResolution: "Bundler", strict: true, noEmit: true }, include: ["app/src"] });
  const files = { ...page, "app/src/main.ts": "export const read = (value: string | null): string => value;" };
  await appFolder({ ...files, "tsconfig.json": config }, async root => {
    await expect(develop(root)).rejects.toThrow("TS2322");
  });
  await appFolder(files, async root => { await develop(root); });
});

test.skipIf(old)("a recipe script runs the Bun of the CLI", async () => {
  await appFolder({
    "app/index.html": "<main></main>",
    "app/build.json": JSON.stringify({ version: 1, files: ["package.json", "package-lock.json", "page.mjs"] }),
    "app/build/package.json": JSON.stringify({ private: true, scripts: { build: "bun page.mjs" } }),
    "app/build/package-lock.json": JSON.stringify({ lockfileVersion: 3, packages: { "": {} } }),
    "app/build/page.mjs": 'await Bun.write("dist/index.html", "<main>Bun " + Bun.version + " " + process.env.BUN_BE_BUN + "</main>");',
  }, async root => {
    expect((await develop(root)).artifact.files["index.html"]).toContain("Bun " + Bun.version + " 1");
  });
});

test.skipIf(!old)("an older Bun is refused with the version to install", async () => {
  await appFolder(page, async root => {
    await expect(develop(root)).rejects.toThrow(`Konae builds apps with Bun ${appBunVersion}`);
  });
});
