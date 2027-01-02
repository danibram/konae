import { expect } from "bun:test";
import { createHash } from "node:crypto";
import { readFile, mkdir, mkdtemp, rm } from "node:fs/promises";
import { openSync, closeSync } from "node:fs";
import path from "node:path";
import { tmpdir } from "node:os";
import { readBuildGeneration } from "./build-generation";

export const cli = process.env.KONAE_TEST_COMPILED_CLI;
export const fixture = path.resolve(import.meta.dirname, "../tests/managed-build/fixture");
export const sha256 = (bytes: Uint8Array | string) => createHash("sha256").update(bytes).digest("hex");

export async function scratch(run: (root: string, env: Record<string, string>) => Promise<void>) {
  const root = await mkdtemp(path.join(tmpdir(), "konae-cli-test-"));
  await mkdir(path.join(root, "home"));
  const env = {
    HOME: path.join(root, "home"), PATH: "/usr/bin:/bin", LANG: "C.UTF-8",
    KONAE_CACHE_DIR: process.env.KONAE_CACHE_DIR ?? path.join(process.env.HOME!, ".cache/konae"),
    KONAE_BUILD_CACHE_DIR: path.join(root, "npm") };
  try { await run(root, env); } finally { await rm(root, { recursive: true, force: true }); }
}

type BuildEvent = {
  v: number; buildId: string; candidateDigest: string; seq: number; kind: string; status?: string;
  exitCode?: number; signal?: string; lastSeq?: number; artifactDigest?: string; stream?: string; text?: string;
  inventory?: { path: string; sha256: string; size: number }[];
  diagnostics?: { path?: string; code: string; line?: number; column?: number }[];
};

export const readEvents = async (file: string): Promise<BuildEvent[]> => {
  const text = await readFile(file, "utf8");
  return text.slice(0, text.lastIndexOf("\n") + 1).split("\n").filter(Boolean).map(line => JSON.parse(line));
};

export function launch(root: string, env: Record<string, string>, name: string, args: string[], interactive = false) {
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

export async function verified(root: string, result: BuildEvent) {
  const inventory = result.inventory!;
  for (const entry of inventory) {
    const bytes = await readFile(path.join(root, "app-folder", entry.path));
    expect(bytes.length).toBe(entry.size);
    expect(sha256(bytes)).toBe(entry.sha256);
  }
  expect(sha256(JSON.stringify(inventory.map(({ path, sha256, size }) => ({ path, sha256, size }))))).toBe(result.artifactDigest!);
  expect(await readBuildGeneration(path.join(root, "app-folder"))).toMatchObject({
    artifactDigest: result.artifactDigest, provenance: { mode: "production" } });
}
