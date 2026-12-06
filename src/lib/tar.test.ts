import { expect, test } from "bun:test";
import { createTar, readTar } from "./tar";

test("round-trips extended paths and preserves the following USTAR entry", async () => {
  const entries = [
    { path: `app/${"a".repeat(105)}.json`, contents: "ascii" },
    { path: `app/${"é".repeat(70)}.txt`, contents: "unicode" },
    { path: "app/index.html", contents: "<main>Fixture</main>" },
  ];
  const archive = createTar(entries);
  const decoder = new TextDecoder();
  expect(readTar(archive).map(({ path, contents }) => ({ path, contents: decoder.decode(contents) }))).toEqual(entries);

  const child = Bun.spawn(["tar", "-xOf", "-", entries[0].path], { stdin: new Blob([archive]), stdout: "pipe" });
  const extracted = await new Response(child.stdout).text();
  expect(await child.exited).toBe(0);
  expect(extracted).toBe(entries[0].contents);
});
