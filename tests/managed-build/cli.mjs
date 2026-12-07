import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { cp, mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const fixture = fileURLToPath(new URL("./fixture", import.meta.url));

export async function artifacts(folder) {
  const entries = [];
  async function visit(relative) {
    for (const item of await readdir(path.join(folder, relative), { withFileTypes: true })) {
      const file = relative + "/" + item.name;
      if (item.isDirectory()) await visit(file);
      else {
        assert(item.isFile(), file);
        const bytes = await readFile(path.join(folder, file));
        entries.push({ path: file, size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") });
      }
    }
  }
  await visit("dist");
  await visit("server");
  return entries.sort((a, b) => Buffer.compare(Buffer.from(a.path), Buffer.from(b.path)));
}

export async function build({ binary, folder, home, cancel = false }) {
  const started = performance.now();
  const process = spawn(binary, ["build", "--dir", folder, "--jsonl"], {
    cwd: folder, env: { HOME: home, PATH: "/usr/bin:/bin", LANG: "C" },
    stdio: ["ignore", "pipe", "pipe"], timeout: 360_000,
  });
  const exit = new Promise((resolve, reject) => {
    process.once("error", reject);
    process.once("close", (code, signal) => resolve({ code, signal }));
  });
  const events = [];
  const metrics = {};
  const collect = async () => {
    const lines = createInterface({ input: process.stdout, crlfDelay: Infinity });
    for await (const line of lines) {
      const event = JSON.parse(line);
      const ms = Math.round(performance.now() - started);
      metrics.firstEventMs ??= ms;
      if (event.kind === "output") metrics.firstOutputMs ??= ms;
      if (event.kind === "diagnostic") metrics.firstDiagnosticMs ??= ms;
      events.push(event);
      if (cancel && events.length === 1) process.kill("SIGINT");
    }
  };
  let completion, stderr;
  try {
    [completion, , stderr] = await Promise.all([exit, collect(), new Response(process.stderr).text()]);
  } finally {
    if (process.exitCode === null && process.signalCode === null) process.kill("SIGKILL");
    await exit;
  }
  assert.equal(completion.signal, null, stderr);
  assert(events.length, "CLI stdout had no build events: " + stderr);
  assert.equal(events.at(-1).kind, "result", "CLI closed stdout without a result");
  assert.equal(events.filter(event => event.kind === "result").length, 1);
  const terminal = events.at(-1);
  for (const [index, event] of events.entries()) {
    assert.equal(event.v, 1);
    assert.equal(event.seq, index + 1);
    assert.equal(event.buildId, terminal.buildId);
    assert.equal(event.candidateDigest, terminal.candidateDigest);
  }
  assert.equal(terminal.lastSeq, events.length);
  metrics.durationMs = Math.round(performance.now() - started);
  return { code: completion.code, terminal, events, metrics };
}

export async function buildFixture(binary, folder, home) {
  await cp(fixture, folder, { recursive: true });
  await mkdir(home, { recursive: true });
  await mkdir(path.join(folder, "dist"));
  await writeFile(path.join(folder, "dist/index.html"), "Old client output");
  await writeFile(path.join(folder, "dist/deleted.txt"), "Old asset");
  const run = () => build({ binary, folder, home });
  const first = await run();
  assert.equal(first.code, 0, JSON.stringify(first.terminal));
  assert.equal(first.terminal.status, "succeeded");
  const entries = await artifacts(folder);
  assert.deepEqual(first.terminal.inventory, entries);
  const canonicalInventory = entries.map(({ path, sha256, size }) => ({ path, sha256, size }));
  assert.equal(first.terminal.artifactDigest, createHash("sha256").update(JSON.stringify(canonicalInventory)).digest("hex"));
  for (const name of ["dist/index.html", "dist/mark.png", "dist/page.js", "dist/src/style.css", "server/hello.mjs", "server/member.mjs", "server/manifest.json"]) {
    assert(entries.some(entry => entry.path === name), name);
  }
  assert(!entries.some(entry => entry.path === "dist/deleted.txt"));
  assert.doesNotMatch(await readFile(path.join(folder, "dist/index.html"), "utf8"), /Old client output/);
  return { entries, artifactDigest: first.terminal.artifactDigest, cold: first.metrics };
}

export async function verifyCli(binary, folder, home) {
  const first = await buildFixture(binary, folder, home);
  const { entries } = first;
  const run = () => build({ binary, folder, home });
  const broken = path.join(folder, "app/functions/member.ts");
  const original = await readFile(broken);
  await writeFile(broken, Buffer.concat([original, Buffer.from('\nconst bad: number = "broken";\n')]));
  const failed = await run();
  assert.equal(failed.code, 1);
  assert.equal(failed.terminal.status, "failed");
  assert(failed.events.some(e => e.kind === "diagnostic" && e.path?.endsWith("functions/member.ts") && e.line > 0),
    "No located diagnostic for the second Function: " + JSON.stringify(failed.terminal));
  assert.deepEqual(await artifacts(folder), entries);
  await writeFile(broken, original);
  const cancelled = await build({ binary, folder, home, cancel: true });
  assert.equal(cancelled.code, 130, JSON.stringify(cancelled.terminal));
  assert.equal(cancelled.terminal.status, "cancelled");
  assert.deepEqual(await artifacts(folder), entries);
  const second = await run();
  assert.equal(second.code, 0, JSON.stringify(second.terminal));
  assert.equal(second.terminal.status, "succeeded");
  assert.equal(second.terminal.artifactDigest, first.artifactDigest);
  assert.deepEqual(await artifacts(folder), entries);
  return { ...first, failed: failed.metrics, warm: second.metrics };
}

if (process.argv[1] && path.resolve(process.argv[1]) === fileURLToPath(import.meta.url)) {
  const binary = process.argv[2];
  if (!binary) throw Error("Run bun tests/managed-build/cli.mjs <packaged-konae>.");
  const root = await mkdtemp(path.join(tmpdir(), "konae-cli-proof-"));
  try {
    console.log(JSON.stringify(await verifyCli(path.resolve(binary), path.join(root, "folder"), path.join(root, "home")), null, 2));
  } finally {
    await rm(root, { force: true, recursive: true });
  }
}
