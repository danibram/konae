import { expect, test } from "bun:test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { skillIndex } from "./docs-site";

test("the public skill index matches the files an agent downloads", async () => {
  const site = path.resolve(import.meta.dir, "../examples/site");
  const index = await Bun.file(path.join(site, "public/discovery/agent-skills/index.json")).json();
  expect(index).toEqual(await skillIndex(site));
  expect(index.skills.length).toBeGreaterThan(0);
});

test("skill names match their directories and digests cover the full file", async () => {
  const site = await mkdtemp(path.join(tmpdir(), "konae-skills-"));
  try {
    const folder = path.join(site, "public/discovery/agent-skills/example");
    await mkdir(folder, { recursive: true });
    const file = path.join(folder, "SKILL.md");
    const source = "---\nname: example\ndescription: Check a test app.\n---\n";
    await writeFile(file, source);
    const before = await skillIndex(site);
    await writeFile(file, source + "Run the app.\n");
    expect((await skillIndex(site)).skills[0].digest).not.toEqual(before.skills[0].digest);
    await writeFile(file, source.replace("example", "other"));
    await expect(skillIndex(site)).rejects.toThrow("example/SKILL.md");
  } finally {
    await rm(site, { recursive: true, force: true });
  }
});
