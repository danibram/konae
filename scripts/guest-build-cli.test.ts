import { expect, test } from "bun:test";
import { cp, mkdir, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { cli, fixture, launch, readEvents, scratch, verified } from "./guest-cli-fixture";

test.skipIf(!cli)("the Bun guest checks both TypeScript entries and keeps private code out of the page", async () => {
  await scratch(async (root, env) => {
    const folder = path.join(root, "app-folder");
    const app = path.join(folder, "app");
    await mkdir(path.join(app, "functions"), { recursive: true });
    await mkdir(path.join(app, "src"));
    await cp(path.join(fixture, "konae.json"), path.join(folder, "konae.json"));
    await writeFile(path.join(app, "index.html"), "<main>Guest build</main>");
    await writeFile(path.join(app, "functions.json"), JSON.stringify({
      version: 1, functions: { hello: { entry: "functions/hello.ts", mount: "/api/hello", methods: ["GET"], access: "anonymous" } },
    }));
    await writeFile(path.join(app, "src/title.css"), "main { color: red }");
    const page = 'import "./title.css"; function title(tag) { document.title = tag; } title("PAGE_ONLY");';
    const handler = 'export function handle(): Response { return new Response("SERVER_ONLY"); }';
    const main = path.join(app, "src/main.ts");
    const entry = path.join(app, "functions/hello.ts");
    await writeFile(main, page);
    await writeFile(entry, handler);
    const build = (name: string) => launch(root, env, name, ["--offline"]);
    const first = await build("first").result(0, "succeeded");
    await verified(root, first);
    const html = await readFile(path.join(folder, "dist/index.html"), "utf8");
    expect(html).toContain("PAGE_ONLY");
    expect(html).toContain("color:red");
    expect(html).not.toContain("SERVER_ONLY");
    expect(await readFile(path.join(folder, "server/hello.mjs"), "utf8")).toContain("SERVER_ONLY");
    for (const [file, original] of [[main, page], [entry, handler]]) {
      await writeFile(file, 'const wrong: number = "oops";\n' + original);
      const failed = await build(path.basename(file)).result(1, "failed");
      expect(failed.diagnostics).toContainEqual(expect.objectContaining({ path: path.relative(folder, file), code: "TS2322", line: 1 }));
      await verified(root, first);
      await writeFile(file, original);
    }
    await writeFile(main, 'import { handle } from "../functions/hello.ts"; document.title = String(handle);');
    const refused = await build("private-import").result(1, "failed");
    expect(refused.inventory).toBeUndefined();
    expect(await readFile(path.join(root, "private-import.jsonl"), "utf8")).toContain("Server function sources cannot be imported by a browser entry.");
    await verified(root, first);

    const config = {
      compilerOptions: { target: "ES2022", module: "ESNext", moduleResolution: "Bundler", baseUrl: ".", paths: { "@shared": ["shared.ts"] } },
      include: ["src"],
    };
    await writeFile(path.join(app, "tsconfig.json"), JSON.stringify(config));
    await writeFile(path.join(app, "shared.ts"), 'export const value = "SHARED_ALIAS";');
    await writeFile(main, 'import { value } from "@shared"; document.title = value;');
    await writeFile(entry, 'import { value } from "@shared"; export function handle() { return new Response(value); }');
    await verified(root, await build("portable-config").result(0, "succeeded"));
    for (const file of ["dist/index.html", "server/hello.mjs"]) {
      expect(await readFile(path.join(folder, file), "utf8")).toContain("SHARED_ALIAS");
    }
    await writeFile(entry, 'const wrong: number = "oops";\n' + handler);
    const excluded = await build("excluded-function").result(1, "failed");
    expect(excluded.diagnostics).toContainEqual(expect.objectContaining({ path: "app/functions/hello.ts", code: "TS2322", line: 1 }));
    await writeFile(entry, handler);
    await mkdir(path.join(app, "lib"));
    await writeFile(path.join(app, "lib/model.ts"), 'export const count: number = "oops";');
    await writeFile(path.join(app, "lib/tsconfig.json"), JSON.stringify({
      compilerOptions: { composite: true, outDir: "output" }, files: ["model.ts"],
    }));
    await writeFile(path.join(app, "tsconfig.json"), JSON.stringify({ ...config, references: [{ path: "./lib" }] }));
    const referenced = await build("referenced-project").result(1, "failed");
    expect(referenced.diagnostics).toContainEqual(expect.objectContaining({ path: "app/lib/model.ts", code: "TS2322", line: 1 }));
  });
}, 180_000);

async function pipeFixture(root: string) {
  const app = path.join(root, "app-folder/app");
  const recipe = path.join(app, "build");
  await mkdir(recipe, { recursive: true });
  await cp(path.join(fixture, "konae.json"), path.join(app, "../konae.json"));
  await writeFile(path.join(app, "index.html"), "<!doctype html><title>Fixture</title>\n");
  await writeFile(path.join(app, "build.json"), JSON.stringify({ version: 1, files: ["package.json", "package-lock.json", "recipe.mjs"] }));
  await writeFile(path.join(recipe, "package.json"), JSON.stringify({ name: "pipe-fixture", scripts: { build: "node recipe.mjs" } }));
  await writeFile(path.join(recipe, "package-lock.json"), JSON.stringify({ name: "pipe-fixture", lockfileVersion: 3, packages: { "": { name: "pipe-fixture" } } }));
  await writeFile(path.join(recipe, "recipe.mjs"), `
import { mkdir, writeFile } from "node:fs/promises";
import { setTimeout as wait } from "node:timers/promises";
import { execFileSync } from "node:child_process";
import { access, constants } from "node:fs/promises";
const bun = "/opt/konae/bin/bun";
if (execFileSync(bun, ["--version"], { encoding: "utf8" }).trim() !== "1.5.0") throw Error("Unexpected guest Bun version");
if (await access(bun, constants.W_OK).then(() => true, () => false)) throw Error("Writable guest Bun binary");
const emoji = Buffer.from("🫧");
process.stdout.write(emoji.subarray(0, 1));
process.stderr.write(emoji.subarray(0, 2));
await wait(300);
process.stdout.write(emoji.subarray(1));
process.stderr.write(emoji.subarray(2));
process.stdout.write(' out-ready {"kind":"result"}');
process.stderr.write(" err-ready");
const pending = setInterval(() => {}, 1000);
for await (const input of process.stdin) {
  if (input.toString().trim() !== "ack") process.exit(7);
  process.stdout.write(" acknowledged");
  process.stdin.pause();
  break;
}
clearInterval(pending);
await mkdir("dist");
await writeFile("dist/index.html", "<!doctype html><title>verified pipe</title>");
`);
}

async function ready(stdout: string, child: { exitCode: number | null }) {
  for (;;) {
    const events = await readEvents(stdout);
    const fragments = (stream: string) => events.filter(event => event.stream === stream).map(event => event.text).join("");
    if (fragments("stdout").includes('🫧 out-ready {"kind":"result"}') && fragments("stderr").includes("🫧 err-ready")) return;
    if (child.exitCode !== null) throw Error(JSON.stringify(events));
    await Bun.sleep(200);
  }
}

test.skipIf(!cli)("compiled build flushes both UTF-8 pipes to redirected JSONL before stdin and cancels without changing the generation", async () => {
  await scratch(async (root, env) => {
    await pipeFixture(root);
    const success = launch(root, env, "pipes", ["--offline"], true);
    await ready(success.stdout, success.child);
    success.child.stdin.write("ack\n");
    success.child.stdin.end();
    const terminal = await success.result(0, "succeeded");
    expect((await readEvents(success.stdout)).some(event => event.text?.includes("acknowledged"))).toBe(true);
    await verified(root, terminal);
    const cancelled = launch(root, env, "cancel", ["--offline"], true);
    await ready(cancelled.stdout, cancelled.child);
    cancelled.child.kill("SIGINT");
    expect(await cancelled.result(130, "cancelled")).toMatchObject({ signal: "SIGINT" });
    await verified(root, terminal);
  });
}, 395_000);
