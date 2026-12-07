import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { readFile, mkdir, mkdtemp, cp, rm, writeFile } from "node:fs/promises";
import { openSync, closeSync } from "node:fs";
import path from "node:path";
import { tmpdir } from "node:os";
import { readBuildGeneration } from "./build-generation";

const cli = process.env.KONAE_TEST_COMPILED_CLI;
const fixture = path.resolve(import.meta.dirname, "../tests/managed-build/fixture");
const sha256 = (bytes: Uint8Array | string) => createHash("sha256").update(bytes).digest("hex");

async function scratch(run: (root: string, env: Record<string, string>) => Promise<void>) {
  const root = await mkdtemp(path.join(tmpdir(), "konae-cli-test-"));
  await mkdir(path.join(root, "home"));
  const env = {
    HOME: path.join(root, "home"), PATH: "/usr/bin:/bin", LANG: "C.UTF-8",
    KONAE_CACHE_DIR: process.env.KONAE_CACHE_DIR ?? path.join(process.env.HOME!, ".cache/konae"),
    KONAE_BUILD_CACHE_DIR: path.join(root, "npm"),
  };
  try { await run(root, env); } finally { await rm(root, { recursive: true, force: true }); }
}

type BuildEvent = {
  v: number; buildId: string; candidateDigest: string; seq: number; kind: string; status?: string;
  exitCode?: number; signal?: string; lastSeq?: number; artifactDigest?: string; stream?: string; text?: string;
  inventory?: { path: string; sha256: string; size: number }[];
  diagnostics?: { path?: string; code: string; line?: number; column?: number }[];
};

const readEvents = async (file: string): Promise<BuildEvent[]> => {
  const text = await readFile(file, "utf8");
  return text.slice(0, text.lastIndexOf("\n") + 1).split("\n").filter(Boolean).map(line => JSON.parse(line));
};

function launch(root: string, env: Record<string, string>, name: string, args: string[], interactive = false) {
  const stdout = path.join(root, name + ".jsonl");
  const stderr = path.join(root, name + ".stderr");
  const out = openSync(stdout, "w");
  const err = openSync(stderr, "w");
  try {
    const child = Bun.spawn([cli!, "build", "--dir", "app-folder", "--jsonl", ...args], { cwd: root, env, stdin: "pipe", stdout: out, stderr: err });
    if (!interactive) child.stdin.end();
    async function result(code: number, status: string) {
      expect(await child.exited).toBe(code);
      expect(await readFile(stderr, "utf8")).toBe("");
      const events = await readEvents(stdout);
      expect(events.filter(event => event.kind === "result")).toHaveLength(1);
      const terminal = events.at(-1)!;
      expect(terminal).toMatchObject({ kind: "result", lastSeq: events.length, status });
      for (const [index, event] of events.entries()) {
        expect(event).toMatchObject({ seq: index + 1, buildId: terminal.buildId, candidateDigest: terminal.candidateDigest, v: 1 });
        if (event.kind === "output") expect(Buffer.byteLength(event.text!)).toBeLessThanOrEqual(8192);
      }
      return terminal;
    }
    return { child, stdout, result };
  } finally { closeSync(out); closeSync(err); }
}

async function verified(root: string, result: BuildEvent) {
  const inventory = result.inventory!;
  for (const entry of inventory) {
    const bytes = await readFile(path.join(root, "app-folder", entry.path));
    expect(bytes.length).toBe(entry.size);
    expect(sha256(bytes)).toBe(entry.sha256);
  }
  expect(sha256(JSON.stringify(inventory.map(({ path, sha256, size }) => ({ path, sha256, size }))))).toBe(result.artifactDigest!);
  expect(await readBuildGeneration(path.join(root, "app-folder"))).toMatchObject({
    artifactDigest: result.artifactDigest, provenance: { mode: "production" },
  });
}

test.skipIf(!cli)("compiled build fetches a cold lock, rebuilds offline and retains the result after a second Function fails", async () => {
  await scratch(async (root, env) => {
    await cp(fixture, path.join(root, "app-folder"), { recursive: true });
    const longAsset = `${"a".repeat(105)}.json`;
    await writeFile(path.join(root, "app-folder", "app", "public", longAsset), "{}");
    const missing = await launch(root, env, "missing", ["--offline"]).result(1, "failed");
    expect(missing.inventory).toBeUndefined();
    const cold = await launch(root, env, "cold", []).result(0, "succeeded");
    expect(cold.inventory?.map(file => file.path)).toEqual(expect.arrayContaining(["dist/index.html", "dist/mark.png", "server/hello.mjs", "server/member.mjs", "server/manifest.json"]));
    expect(cold.inventory).toContainEqual({ path: `dist/${longAsset}`, sha256: sha256("{}"), size: 2 });
    await verified(root, cold);
    const offline = await launch(root, env, "offline", ["--offline"]).result(0, "succeeded");
    expect(offline.artifactDigest).toBe(cold.artifactDigest!);
    await writeFile(path.join(root, "app-folder/app/functions/member.ts"), 'export function handle(): number { return "type error"; }\n');
    const invalid = await launch(root, env, "invalid", ["--offline"]).result(1, "failed");
    expect(invalid.diagnostics).toEqual(expect.arrayContaining([
      expect.objectContaining({ path: "app/functions/member.ts", code: "TS2322", line: 1 }),
    ]));
    expect(invalid.inventory).toBeUndefined();
    await verified(root, cold);
  });
}, 480_000);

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
