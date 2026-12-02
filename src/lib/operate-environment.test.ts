import { expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";


const root = path.resolve(import.meta.dir, "../..");
const crates = ["kernel", "konae"].map((crate) => path.join(root, "kernel-rs", crate, "src"));
const bucketFields = ["BUCKET", "ENDPOINT", "REGION", "ACCESS_KEY", "SECRET_KEY", "PATH_STYLE"];

test("docs/operate.md names every KONAE_ variable the Kernel reads", () => {
  const read = new Set(
    crates.flatMap((dir) => readdirSync(dir, { recursive: true })
      .filter((name) => name.endsWith(".rs") && !name.split(path.sep).includes("tests")
        && path.basename(name) !== "tests.rs" && !name.endsWith("_tests.rs"))
      .flatMap((name) => {
        const source = readFileSync(path.join(dir, name), "utf8").split("#[cfg(test)]")[0];
        return [...source.matchAll(/"(KONAE_[A-Z0-9_]+)"/g)].flatMap(([, name]) => {
          if (name === "KONAE_S3") return bucketFields.map((field) => `${name}_${field}`);
          if (name === "KONAE_COPY_S3") return [name, ...bucketFields.map((field) => `${name}_${field}`)];
          return [name];
        });
      })),
  );
  expect(read.size).toBeGreaterThan(30);
  const page = readFileSync(path.join(root, "docs/operate.md"), "utf8");
  expect([...read].filter((name) => !page.includes(`\`${name}\``)).sort()).toEqual([]);
});
