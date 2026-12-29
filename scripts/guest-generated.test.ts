import { expect } from "bun:test";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { readBuildGeneration } from "./build-generation";
import { folder, guestRecipe, publicBuild, put, recipe } from "./recipe-fixture";

guestRecipe("the public CLI calls the generated v1 entry and holds both artifacts on a second-Function type error", async () => {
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
