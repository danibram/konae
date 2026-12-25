import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { runInNewContext } from "node:vm";
import { buildLocal } from "./konae";
import { exportLocal } from "./native-release.testing";

let root: string;

const settings = { id: "types_fixture", name: "Types", slug: "types", visibility: "public", manifest: { version: 1 } };
const put = (file: string, text: string) => writeFile(path.join(root, "app", file), text);
const config = (value: object) => put("tsconfig.json", JSON.stringify(value));

beforeEach(async () => {
  root = await mkdtemp(path.join(tmpdir(), "konae-standard-types-"));
  await mkdir(path.join(root, "app/src"), { recursive: true });
  await writeFile(path.join(root, "konae.json"), JSON.stringify(settings));
  await put("index.html", '<main>Types</main><script type="module" src="./page.js"></script>');
  await put("page.js", 'document.body.dataset.count = "ready";');
});

afterEach(() => rm(root, { force: true, recursive: true }));

test.each([false, true])("the standard build checks a TypeScript file listed outside src and functions (managed: %s)", async managed => {
  await config({ files: ["logic.ts"] });
  await put("logic.ts", 'export const count: number = "wrong";');
  await put("page.js", 'import { count } from "./logic.ts"; document.body.dataset.count = String(count);');
  await expect(buildLocal(root, { managed })).rejects.toThrow(/app\/logic\.ts.*TS2322/);

  await put("logic.ts", "export const count: number = 42;");
  await put("src/excluded.ts", 'const ignored: number = "outside the program";');
  expect((await buildLocal(root, { managed })).artifact.files["page.js"]).toContain("42");
  if (!managed) {
    await put("logic.ts", 'export const count: number = "wrong again";');
    await expect(exportLocal(root, path.join(root, "exported"))).rejects.toThrow(/app\/logic\.ts.*TS2322/);
  }
});

test("the standard build checks JavaScript selected by an inherited config", async () => {
  await config({ extends: "./base.json" });
  await put("base.json", '{"compilerOptions":{"checkJs":true},"include":["page.js"]}');
  await put("page.js", '/** @type {number} */\nconst count = "wrong";\ndocument.body.dataset.count = String(count);');
  await expect(buildLocal(root, { managed: true })).rejects.toThrow(/app\/page\.js.*TS2322/);
});

test("the standard build checks TypeScript imported by a configured JavaScript root", async () => {
  await config({ compilerOptions: { allowJs: true }, files: ["page.js"] });
  await put("src/imported.ts", 'export const count: number = "wrong";');
  await put("page.js", 'import { count } from "./src/imported"; document.body.dataset.count = String(count);');
  await expect(buildLocal(root, { managed: true })).rejects.toThrow(/app\/src\/imported\.ts.*TS2322/);
});

test("a JS app can use portable aliases without opting into type checking", async () => {
  await config({ compilerOptions: { paths: { "@fixture/count": ["./count.js"] } } });
  await put("count.js", 'export const marker = "portable-alias";');
  await put("page.js", 'import { marker } from "@fixture/count"; document.body.dataset.count = marker;');
  expect((await buildLocal(root, { managed: true })).artifact.files["page.js"]).toContain("portable-alias");
});

test("a portable solution checks the roots of its referenced project", async () => {
  await config({ files: [], references: [{ path: "./src" }] });
  await put("src/tsconfig.json", '{"compilerOptions":{"composite":true,"strict":true},"include":["model.ts"]}');
  await put("src/model.ts", "export const count: number = 28;");
  await put("page.js", 'import { count } from "./src/model.ts"; document.body.dataset.count = String(count);');
  expect((await buildLocal(root, { managed: true })).artifact.files["page.js"]).toContain("28");
  await put("src/model.ts", 'export const count: number = "wrong";');
  await expect(buildLocal(root, { managed: true })).rejects.toThrow(/app\/src\/model\.ts.*TS2322/);
});

test("a portable project uses fresh declarations from a referenced project without writing its output directory", async () => {
  await mkdir(path.join(root, "app/shared"));
  await put("shared/tsconfig.json", '{"compilerOptions":{"composite":true,"outDir":"output"},"files":["model.ts"]}');
  await put("shared/model.ts", "export const count: number = 21;");
  await config({ compilerOptions: { strict: true }, files: ["src/main.ts"], references: [{ path: "./shared" }] });
  await put("src/main.ts", 'import { count } from "../shared/model"; export const total: number = count * 2;');
  await put("page.js", 'import { total } from "./src/main.ts"; document.body.dataset.count = String(total);');
  for (const managed of [false, true]) {
    const document = { body: { dataset: { count: "" } } };
    const { artifact } = await buildLocal(root, { managed });
    runInNewContext(artifact.files["page.js"], { document });
    expect(document.body.dataset.count).toBe("42");
    await expect(stat(path.join(root, "app/shared/output"))).rejects.toHaveProperty("code", "ENOENT");
  }
  await put("shared/model.ts", 'export const count: string = "updated";');
  await expect(buildLocal(root, { managed: true })).rejects.toThrow(/app\/src\/main\.ts.*TS2362/);
});

test("the standard build checks a declared Function entry omitted from the config", async () => {
  await writeFile(path.join(root, "konae.json"), JSON.stringify({
...settings, modules: { functions: { on: true } } }));
  await config({ compilerOptions: { strict: true }, include: ["src"] });
  await mkdir(path.join(root, "app/functions"));
  await put("functions.json", JSON.stringify({ version: 1, functions: {
    hello: { entry: "functions/hello.ts", mount: "/api/hello", methods: ["GET"], access: "anonymous" } } }));
  await put("functions/hello.ts", 'export function handle() { const count: number = "wrong"; return new Response(String(count)); }');
  await expect(buildLocal(root, { managed: true })).rejects.toThrow(/app\/functions\/hello\.ts.*TS2322/);
});

test("standard builds carry the Function client and operations into the reviewed artifacts", async () => {
  await writeFile(path.join(root, "konae.json"), JSON.stringify({
...settings, modules: { functions: { on: true }, files: { on: true }, auth: { on: true } } }));
  await mkdir(path.join(root, "app/functions"));
  const client = { input: { fileId: "string" }, responses: { 200: { found: "boolean" } } };
  await put("functions.json", JSON.stringify({ version: 1, functions: {
    lookup: { entry: "functions/lookup.js", mount: "/api/lookup", methods: ["GET"], access: "authenticated", operations: ["files.open"], client },
  } }));
  await put("functions/lookup.js", 'export function handle() { return Response.json({ found: true }); }');
  const output = await buildLocal(root, { managed: true });
  const manifest = JSON.parse(await readFile(path.join(root, "server/manifest.json"), "utf8"));
  expect(manifest.manifest.functions.lookup).toMatchObject({ operations: ["files.open"], client });
  expect(output.artifact.files["index.html"]).toContain("/api/lookup");
  expect(await readFile(path.join(root, "function-client.d.ts"), "utf8")).toContain("lookup");
});
