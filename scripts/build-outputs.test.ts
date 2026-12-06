import { expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import fixture from "../tests/fixtures/functions-v2-artifact/case.json";
import { commitBuildGeneration } from "./build-generation";
import { collectBuildOutputs } from "./build-outputs";

const manifestPath = "server/manifest.json";

test("the v2 collector freezes the compact recipe manifest in Kernel format", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "konae-v2-outputs-"));
  try {
    for (const [file, contents] of Object.entries(fixture.outputs)) {
      const target = path.join(root, file);
      await mkdir(path.dirname(target), { recursive: true });
      await writeFile(target, contents);
    }
    const result = await collectBuildOutputs(root, { files: fixture.sources }, {
      id: "app_fixture", name: "Fixture", slug: "fixture", kernel: "0.14.4",
      visibility: "public", manifest: {}, modules: fixture.modules,
    });
    const canonical = await readFile(new URL("../tests/fixtures/functions-v2-artifact/canonical.json", import.meta.url));
    expect(await readFile(path.join(root, manifestPath), "utf8")).toBe(fixture.outputs[manifestPath]);

    const generation = await commitBuildGeneration(root, result.entries);
    expect(await readFile(path.join(generation.directory, manifestPath))).toEqual(canonical);
    expect(generation.inventory).toEqual(fixture.inventory);
    expect(generation.artifactDigest).toBe(fixture.artifactDigest);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
