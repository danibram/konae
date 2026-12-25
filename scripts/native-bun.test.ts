import { expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rm, symlink, writeFile } from "node:fs/promises";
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
    "app/build/page.mjs": 'await Bun.write("dist/index.html", "<main>Bun " + Bun.version + "</main>");',
  }, async root => {
    expect((await develop(root)).artifact.files["index.html"]).toContain("Bun " + Bun.version);
  });
});

test.skipIf(!old)("an older Bun is refused with the version to install", async () => {
  await appFolder(page, async root => {
    await expect(develop(root)).rejects.toThrow(`Konae builds apps with Bun ${appBunVersion}`);
  });
});
