import { expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";


const root = path.resolve(import.meta.dir, "../..");
const crates = ["kernel", "konae"].map((crate) => path.join(root, "kernel-rs", crate, "src"));
const bucketFields = ["BUCKET", "ENDPOINT", "REGION", "ACCESS_KEY", "SECRET_KEY", "PATH_STYLE"];
const bucketPrefixes = new Set(["KONAE_S3", "KONAE_COPY_S3", "KONAE_DURABILITY_S3", "KONAE_STORAGE_S3"]);

test("docs/operate.md names every KONAE_ variable the Kernel reads", () => {
  const read = new Set(
    crates.flatMap((dir) => readdirSync(dir, { recursive: true })
      .filter((name) => name.endsWith(".rs") && !name.split(path.sep).includes("tests")
        && path.basename(name) !== "tests.rs" && !name.endsWith("_tests.rs"))
      .flatMap((name) => {
        const source = readFileSync(path.join(dir, name), "utf8").split("#[cfg(test)]")[0];
        return [...source.matchAll(/"(KONAE_[A-Z0-9_]+)"/g)].flatMap(([, name]) => {
          if (!bucketPrefixes.has(name)) return [name];
          const fields = bucketFields.map((field) => `${name}_${field}`);
          return name === "KONAE_COPY_S3" ? [name, ...fields] : fields;
        });
      })),
  );
  expect(read.size).toBeGreaterThan(30);
  const page = readFileSync(path.join(root, "docs/operate.md"), "utf8");
  expect([...read].filter((name) => !page.includes(`\`${name}\``)).sort()).toEqual([]);
});
