import { expect, test } from "bun:test";
import { existsSync, readFileSync } from "node:fs";

test("the Gardening guide leads to existing examples and checks", () => {
  const guide = readFileSync(new URL("../AGENTS.md", import.meta.url), "utf8");
  const map = new URL("../docs/architecture.md", import.meta.url);
  const gardening = guide.split("## Gardening\n")[1]?.split("\n## ")[0];
  expect(gardening).toContain("(docs/architecture.md#domain-map)");
  const section = readFileSync(map, "utf8").split("## Domain map\n")[1]?.split("\n## ")[0];
  const links = Array.from(section.matchAll(/\]\((\.\.?\/[^)#]+)(?:#[^)]*)?\)/g), match => match[1]);
  expect(links.length).toBeGreaterThan(0);
  const missing = links.filter(path => !existsSync(new URL(path, map)));
  expect(missing, "Update the domain map when an example moves.").toEqual([]);
});
