import { onTestFinished, test } from "bun:test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";

const settings = { id: "recipes", name: "Recipes", slug: "recipes", kernel: "0.14.4", visibility: "public", manifest: {}, modules: { functions: { on: true } } };
const functions = Object.fromEntries(["alpha", "beta"].map(name => ([name, {
  entry: `functions/${name}.ts`, mount: `/api/${name}`, methods: ["GET"], access: "anonymous",
}])));

export async function put(root: string, file: string, contents: string | Uint8Array) {
  const target = path.join(root, file);
  await mkdir(path.dirname(target), { recursive: true });
  await writeFile(target, contents);
}

export async function recipe(root: string, version: 1 | 2, code: string, build = "node scripts/build.mjs") {
  const files = ["package.json", "package-lock.json"];
  if (code) files.push("scripts/build.mjs");
  const pkg = { name: "recipe", private: true, scripts: { build } };
  await put(root, "app/build.json", JSON.stringify({ version, files, ...(version === 2 ? { server: "recipe" } : {}) }));
  await put(root, "app/build/package.json", JSON.stringify(pkg));
  await put(root, "app/build/package-lock.json", '{"name":"recipe","lockfileVersion":3,"packages":{"":{"name":"recipe"}}}');
  if (code) await put(root, "app/build/scripts/build.mjs", code);
}

const release = process.env.KONAE_TEST_RELEASE_CLI;
type Event = { kind: string; status?: string; text?: string; message?: string; artifactDigest?: string; inventory?: { path: string; sha256: string; size: number }[] };
export async function publicBuild(root: string, options: string[] = []) {
  const executable = release ? [release] : [process.execPath, path.join(import.meta.dir, "konae.ts")];
  const child = Bun.spawn([...executable, "build", "--dir", root, "--jsonl", "--offline", ...options], { stdin: "ignore", stdout: "pipe", stderr: "pipe" });
  const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
  const events: Event[] = stdout.trim().split("\n").filter(Boolean).map(line => JSON.parse(line));
  return { code, events, terminal: events.at(-1), trace: stdout + stderr };
}

export async function folder() {
  const root = await mkdtemp(path.join(tmpdir(), "konae-recipe-"));
  onTestFinished(() => rm(root, { recursive: true, force: true }));
  await put(root, "konae.json", JSON.stringify(settings));
  await put(root, "app/index.html", '<main class="label"><img src="logo.bin">Recipe</main>');
  await put(root, "app/public/logo.bin", Uint8Array.of(0, 0xfd, 0xff));
  await put(root, "app/src/main.tsx", 'import "./theme.css"; import { label } from "../shared"; document.body.dataset.label = label;');
  await put(root, "app/src/theme.css", ".label { color: red }");
  await put(root, "app/shared.ts", 'export const label = "shared-label";');
  await put(root, "app/functions.json", JSON.stringify({ version: 1, functions }));
  await put(root, "app/functions/alpha.ts", 'import { label } from "../shared"; export function handle() { return new Response(label); }');
  await put(root, "app/functions/beta.ts", 'export function handle() { return new Response("source-beta"); }');
  return root;
}

export const guestRecipe = test.skipIf(!release && !process.env.KONAE_TEST_GUEST_BUILD);
