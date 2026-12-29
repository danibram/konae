import { expect, test } from "bun:test";
import { cp, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { cli, fixture, launch, scratch, sha256, verified } from "./guest-cli-fixture";

test.skipIf(!cli)("compiled build fetches a cold lock, rebuilds offline and retains the result after a second Function fails", async () => {
  await scratch(async (root, env) => {
    await cp(fixture, path.join(root, "app-folder"), { recursive: true });
    const page = path.join(root, "app-folder/app/src/main.tsx");
    await writeFile(page, await readFile(page, "utf8") + '\nimport { urlAlphabet } from "nanoid"; document.body.dataset.alphabet = urlAlphabet;');
    const longAsset = `${"a".repeat(105)}.json`;
    await writeFile(path.join(root, "app-folder", "app", "public", longAsset), "{}");
    const missing = await launch(root, env, "missing", ["--offline"]).result(1, "failed");
    expect(missing.inventory).toBeUndefined();
    const lock = path.join(root, "app-folder/app/package-lock.json");
    const original = await readFile(lock, "utf8");
    const cold = await launch(root, env, "cold", []).result(0, "succeeded");
    expect(await readFile(path.join(root, "cold.jsonl"), "utf8")).toContain("bun install v1.5.0");
    expect(await readFile(lock, "utf8")).toBe(original);
    expect(await Bun.file(path.join(root, "app-folder/app/bun.lock")).exists()).toBe(false);
    expect(cold.inventory?.map(file => file.path)).toEqual(expect.arrayContaining(["dist/index.html", "dist/mark.png", "server/hello.mjs", "server/member.mjs", "server/manifest.json"]));
    expect(cold.inventory).toContainEqual({ path: `dist/${longAsset}`, sha256: sha256("{}"), size: 2 });
    await verified(root, cold);
    const client = await readFile(path.join(root, "app-folder/dist/page.js"), "utf8");
    expect(client).toContain("alphabet");
    expect(client).not.toContain('from "nanoid"');
    const { handle } = await import(path.join(root, "app-folder/server/member.mjs"));
    expect(await handle().json()).toEqual({ alphabetLength: 64 });
    const offline = await launch(root, env, "offline", ["--offline"]).result(0, "succeeded");
    expect(offline.artifactDigest).toBe(cold.artifactDigest!);
    await writeFile(path.join(root, "app-folder/app/functions/member.ts"), 'export function handle(): number { return "type error"; }\n');
    const invalid = await launch(root, env, "invalid", ["--offline"]).result(1, "failed");
    expect(invalid.diagnostics).toEqual(expect.arrayContaining([
      expect.objectContaining({ path: "app/functions/member.ts", code: "TS2322", line: 1 })]));
    expect(invalid.inventory).toBeUndefined();
    await verified(root, cold);
  });
}, 480_000);
