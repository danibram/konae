import { expect, test } from "bun:test";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { integrationGroups } from "./test-groups";

test("Bun runs each integration file once and picks up new nested tests", async () => {
  const cwd = await mkdtemp(join(tmpdir(), "konae-test-groups-"));
  try {
    const files = [...new Bun.Glob("tests/*.test.ts").scanSync({ cwd: join(import.meta.dir, "..") }), "tests/nested/new.test.ts"];
    for (const file of [...files, "src/outside.test.ts"]) {
      await Bun.write(join(cwd, file), `
        import { test } from "bun:test";
        import { appendFileSync } from "node:fs";
        test("record", () => appendFileSync("ran", ${JSON.stringify(file + "\n")}));
      `);
    }

    const groups = integrationGroups();
    expect(groups).toHaveLength(3);
    for (const args of groups) {
      const result = Bun.spawnSync([process.execPath, "test", ...args], { cwd });
      expect(result.exitCode, result.stderr.toString()).toBe(0);
    }
    const ran = await readFile(join(cwd, "ran"), "utf8");
    expect(ran.trim().split("\n").sort()).toEqual(files.sort());
  } finally {
    await rm(cwd, { force: true, recursive: true });
  }
});
