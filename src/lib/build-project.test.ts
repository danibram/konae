import { expect, test } from "bun:test";
import { mkdtemp, mkdir, rm, symlink, writeFile } from "node:fs/promises";
import os from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import declarationCases from "../../kernel-rs/kernel/src/build-project-cases.json";
import { createDefaultManifest } from "../deployments/manifest";
import { createProjectExport } from "./export-project";
import { readAppFolder } from "./import-folder";
import { readTar } from "./tar";
import { buildProjectEntries, parseBuildProject } from "./build-project";
import { buildProjectEntriesFromDisk } from "./build-project-disk";

const manifest = (files: string[]) => JSON.stringify({ version: 1, files });
const source = (files: string[]) => ({ files: {
  "build.json": manifest(files),
  ...Object.fromEntries(files.map((file) => [`build/${file}`, `contents of ${file}`])),
} });

test("projects only declared build sources to the folder root and closes relative imports", () => {
  const entries = buildProjectEntries({ files: {
    "build.json": manifest(["package.json", "package-lock.json", "scripts/app-build.mjs", "scripts/helper.mjs"]),
    "build/package.json": '{"scripts":{"build":"node scripts/app-build.mjs"}}',
    "build/package-lock.json": "{}",
    "build/scripts/app-build.mjs": 'import "./helper.mjs";',
    "build/scripts/helper.mjs": "export const built = true;",
    "build/scripts/unlisted.mjs": "this file must stay app source only",
  } });
  expect(entries).toEqual([
    { path: "package.json", contents: '{"scripts":{"build":"node scripts/app-build.mjs"}}' },
    { path: "package-lock.json", contents: "{}" },
    { path: "scripts/app-build.mjs", contents: 'import "./helper.mjs";' },
    { path: "scripts/helper.mjs", contents: "export const built = true;" },
  ]);
});

test("rejects paths that escape or replace app data, release state, or credentials", () => {
  for (const forbidden of [
    "../.env", "/tmp/secrets.json", "C:/app/package.json", "scripts/../konae.json", "app/functions.json",
    "dist/index.html", "server/manifest.json", "data/database.sqlite", "releases/latest.json", ".konae/private.json",
    ".git/config", ".npmrc", "scripts/credentials.json", "scripts/session-token.json", "scripts/private.pem",
  ]) {
    expect(() => buildProjectEntries(source([forbidden]))).toThrow("forbidden or non-normalized path");
  }
});

test("refuses missing build sources and unresolved relative imports", () => {
  const required = ["package.json", "package-lock.json", "scripts/app-build.mjs"];
  expect(() => buildProjectEntries({ files: { "build.json": manifest(required), "build/package.json": '{"scripts":{"build":"node scripts/app-build.mjs"}}', "build/package-lock.json": "{}" } })).toThrow("names missing or invalid source");
  expect(() => buildProjectEntries({ files: {
    "build.json": manifest(required),
    "build/package.json": '{"scripts":{"build":"node scripts/app-build.mjs"}}',
    "build/package-lock.json": "{}",
    "build/scripts/app-build.mjs": 'import "./missing.mjs";',
  } })).toThrow("imports \"./missing.mjs\"");
});

test("refuses a symlink anywhere in the declared build source path", async () => {
  const root = await mkdtemp(path.join(os.tmpdir(), "konae-build-project-"));
  const outside = await mkdtemp(path.join(os.tmpdir(), "konae-build-outside-"));
  try {
    await mkdir(path.join(root, "build", "scripts"), { recursive: true });
    await writeFile(path.join(root, "build.json"), manifest(["scripts/app-build.mjs"]));
    await writeFile(path.join(outside, "app-build.mjs"), "console.log('outside');");
    await symlink(outside, path.join(root, "build", "scripts", "linked"), "dir");
    await symlink(path.join(outside, "app-build.mjs"), path.join(root, "build", "scripts", "app-build.mjs"));
    await expect(buildProjectEntriesFromDisk(root)).rejects.toThrow("traverses a symbolic link");
  } finally {
    await rm(root, { recursive: true, force: true });
    await rm(outside, { recursive: true, force: true });
  }
});

for (const { name, declaration, error, replace } of declarationCases.cases) {
  test("recipe declaration: " + name, async () => {
    const raw = JSON.stringify(declaration);
    const files: Record<string, string> = { ...declarationCases.sources, ...replace, "build.json": raw };
    const root = await mkdtemp(path.join(os.tmpdir(), "konae-recipe-"));
    try {
      for (const [file, contents] of Object.entries(files)) {
        const target = path.join(root, file);
        await mkdir(path.dirname(target), { recursive: true });
        await writeFile(target, contents);
      }
      if (error) {
        expect(() => parseBuildProject({ files })).toThrow(new Error(error));
        expect(() => buildProjectEntries({ files })).toThrow(new Error(error));
        await expect(buildProjectEntriesFromDisk(root)).rejects.toThrow(new Error(error));
      } else {
        expect(parseBuildProject({ files })).toEqual(declaration);
        expect(parseBuildProject(raw, { files })).toEqual(declaration);
        const entries = declaration.files.map(path => ({ path, contents: files[`build/${path}`] }));
        expect(buildProjectEntries({ files })).toEqual(entries);
        expect(await buildProjectEntriesFromDisk(root)).toEqual(entries);
      }
    } finally {
      await rm(root, { recursive: true, force: true });
    }
  });
}

test("a folder without a recipe keeps the standard build", () => {
  const sources = { files: { "app.js": "" } };
  expect(parseBuildProject(sources)).toBeUndefined();
  expect(buildProjectEntries(sources)).toEqual([]);
});

test("v2 export and import preserve the authored helper and its app module", async () => {
  const declaration = { version: 2, server: "recipe", files: ["scripts/build.mjs", "package.json", "package-lock.json"] };
  const draft = {
    id: "recipe", name: "Recipe", slug: "recipe", updatedAt: 0, directories: [],
    manifest: createDefaultManifest(), files: { "build.json": JSON.stringify(declaration), ...declarationCases.sources },
  };
  const first = await createProjectExport(draft);
  expect(first.sourcesOnly).toBe(true);
  const bytes = new Uint8Array(await first.blob.arrayBuffer());
  const imported = readAppFolder(bytes);
  expect(imported.sources.files).toEqual(draft.files);
  expect(parseBuildProject(imported.sources)).toEqual(declaration);
  const second = await createProjectExport({ ...draft, ...imported.sources });
  const secondArchive = new Uint8Array(await second.blob.arrayBuffer());
  for (const archive of [bytes, secondArchive]) {
    const entries = readTar(archive);
    for (const file of declaration.files) {
      const expected = new TextEncoder().encode(imported.sources.files[`build/${file}`]);
      const authored = entries.filter(entry => entry.path === `recipe/${file}`);
      expect(authored.map(entry => entry.contents)).toEqual([expected]);
    }
  }
  const root = await mkdtemp(path.join(os.tmpdir(), "konae-imported-recipe-"));
  try {
    for (const { path: file, contents } of readTar(secondArchive)) {
      const target = path.join(root, file);
      await mkdir(path.dirname(target), { recursive: true });
      await writeFile(target, contents);
    }
    const helper = await import(pathToFileURL(path.join(root, "recipe/scripts/build.mjs")).href);
    expect(helper.label).toBe("authored");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
