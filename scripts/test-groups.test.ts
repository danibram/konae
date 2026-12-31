import { expect, test } from "bun:test";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { copyFile, guestTimings, hostGroups, integrationGroups, managedFile, otherGroups } from "./test-groups";

test("Bun runs each integration file once and picks up new nested tests", async () => {
  const cwd = await mkdtemp(join(tmpdir(), "konae-test-groups-"));
  try {
    const files = [...new Bun.Glob("tests/*.test.ts").scanSync({ cwd: join(import.meta.dir, "..") }), "tests/nested/new.test.ts"];
    const local = ["scripts/konae-export.test.ts", "scripts/new.integration.test.ts"];
    const guest = Object.keys(guestTimings);
    const remaining = ["scripts/another.test.ts", "src/outside.test.ts", ...guest];
    const outside = [...local, ...remaining];
    for (const file of [...files, ...outside]) {
      await Bun.write(join(cwd, file), `
        import { test } from "bun:test";
        import { appendFileSync } from "node:fs";
        test("record", () => appendFileSync("ran", ${JSON.stringify(file + "\n")}));
      `);
    }

    async function run(args: string[]) {
      const result = Bun.spawnSync([process.execPath, "test", ...args], { cwd });
      expect(result.exitCode, result.stderr.toString()).toBe(0);
      const ran = await readFile(join(cwd, "ran"), "utf8");
      await rm(join(cwd, "ran"));
      return ran.trim().split("\n").sort();
    }

    const groups = integrationGroups();
    expect(groups).toHaveLength(3);
    const integrations: string[] = [];
    for (const group of groups) integrations.push(...await run(group));
    expect(integrations.sort()).toEqual(files.sort());

    const [localGroup, rest] = otherGroups(true, cwd);
    expect(await run(localGroup)).toEqual(local.sort());
    expect(await run(rest)).toEqual(remaining.sort());
    expect(await run(otherGroups(false)[0])).toEqual(outside.sort());

    const special = [managedFile, copyFile, ...guest];
    for (const [split, integrations] of [[false, false], [true, false], [true, true]]) {
      const ran = [...special];
      for (const group of hostGroups(split, integrations, cwd)) ran.push(...await run(group));
      expect(ran.sort()).toEqual([...files, ...outside].sort());
    }
  } finally {
    await rm(cwd, { force: true, recursive: true });
  }
});
