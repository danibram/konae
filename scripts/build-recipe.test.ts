import { expect, test } from "bun:test";
import { mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { generatedBuildScript } from "../src/lib/app-folder";
import { appTypeScriptConfig } from "../src/lib/typecheck-app.mjs";
import { isReleasedWrapper } from "./build-recipe";
import { requirePortableTypeConfig } from "./portable-type-config";

// Folders keep this script after an upgrade. An unknown one counts as a custom build, and publish would send its old dist/.
test("the list of generated scripts holds the current one", () => {
  expect(isReleasedWrapper(generatedBuildScript())).toBe(true);
  expect(isReleasedWrapper(generatedBuildScript() + "\n")).toBe(false);
});

test("the type settings that an earlier version generated are not a custom configuration", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "konae-type-settings-"));
  const check = async (config: object) => {
    await writeFile(path.join(root, "tsconfig.json"), JSON.stringify(config));
    return requirePortableTypeConfig(root, { files: {} });
  };
  try {
    await check(appTypeScriptConfig);
    await check({ ...appTypeScriptConfig, include: ["app/src", "actions.d.ts"] });
    await expect(check({ ...appTypeScriptConfig, include: ["app/src", "lib"] })).rejects.toThrow("app/tsconfig.json");
    await expect(check({ ...appTypeScriptConfig, compilerOptions: { ...appTypeScriptConfig.compilerOptions, strict: true } })).rejects.toThrow("app/tsconfig.json");
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
