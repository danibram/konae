import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import type { StaticArtifact } from "../src/lib/static-artifact.js";
import { checkAssetReferences, readAssets } from "./project-assets";

let root: string;
beforeEach(async () => {
  root = await mkdtemp(path.join(tmpdir(), "konae-assets-"));
  await mkdir(path.join(root, "assets/audio"), { recursive: true });
  await writeFile(path.join(root, "assets/audio/a.ogg"), "OggS");
});
afterEach(async () => { await rm(root, { recursive: true, force: true }); });

const artifact = (files: Record<string, string>): StaticArtifact => ({ version: 1, entrypoint: "index.html", files });

test.each([
  ["a page", { "index.html": '<audio src="/assets/audio/FILE"></audio>' }],
  ["a page with a declared path", { "index.html": "", "lesson.html": '<audio src="../assets/audio/FILE"></audio>' }],
  ["a stylesheet", { "index.html": "", "css/site.css": "main { background: url(../assets/audio/FILE) }" }],
])("%s can name only the static assets that the folder holds", async (_, files) => {
  const naming = (name: string) => artifact(Object.fromEntries(Object.entries(files).map(([file, text]) => [file, text.replace("FILE", name)])));
  const assets = await readAssets(root);
  expect(() => checkAssetReferences(naming("a.ogg"), assets)).not.toThrow();
  expect(() => checkAssetReferences(naming("b.ogg"), assets)).toThrow("but the Capsule holds no assets/audio/b.ogg.");
  expect(() => checkAssetReferences(naming("a.ogg"))).toThrow("but the Capsule holds no assets/audio/a.ogg.");
});

test("a file that the build publishes under assets/ needs no static asset", () => {
  expect(() => checkAssetReferences(artifact({ "index.html": '<img src="assets/logo.svg">', "assets/logo.svg": "<svg/>" }))).not.toThrow();
});
