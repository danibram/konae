import { afterEach, beforeEach, expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rm, stat, writeFile } from "node:fs/promises";
import path from "node:path";
import { tmpdir } from "node:os";
import { freezeCandidate } from "../src/deployments/source-digest-identity";
import { ReleaseOutcomeUnknown } from "../src/deployments/release";
import { McpError } from "../src/mcp/client";
import { buildRemote } from "./managed-build-cli";
import { publishManagedLocal, readManagedCandidate } from "./managed-release";
import { fingerprintSourceTree, readSourceTree } from "./source-tree";
import { sourceRevisionScope } from "./source-revision";

const settings = {
  id: "app_review", name: "Folder", slug: "folder", manifest: { version: 1 as const }, visibility: "private" as const,
  modules: { functions: { on: true } }, contactEmail: "owner@example.test", signInMethods: ["password" as const],
  signupPolicy: { mode: "invitation" as const, allowlist: [] } };
const source = { "index.html": "<html>review</html>", "asset.bin": "/w==" };
const ownerId = "owner";
const artifactDigest = "d".repeat(64);
const inputDigest = "b".repeat(64);
const projectId = settings.id;
const review = { buildRef: "opaque", reviewedArtifactDigest: artifactDigest };
const schema = { confirmation: "confirm", statements: [], losses: [] };
let root: string;

test.each([
  { file: "tsconfig.json", contents: '{"compilerOptions":{"strict":true}}' },
  { file: "app/tsconfig.json", contents: '{"extends":"./tsconfig.json"}' },
  { file: "package.json", contents: '{"scripts":{"build":"node legacy.mjs"}}' },
  { file: "package.json", contents: '{"scripts":{"build":"node scripts/build.mjs"}}', wrapper: "console.log('own recipe');" },
])("remote build checks $file before creating a project", async ({ file, contents, wrapper }) => {
  await writeFile(path.join(root, file), contents);
  if (wrapper) {
    await mkdir(path.join(root, "scripts"));
    await writeFile(path.join(root, "scripts/build.mjs"), wrapper);
  }
  const calls: string[] = [];
  const unexpected = () => Promise.reject(Error("The installation should only receive session_inspect."));
  const previous = process.exitCode;
  try {
    await buildRemote({
      root,
      installation: "https://example.test",
      jsonl: false, client: { async call<T>(tool: string) { calls.push(tool);
          if (tool !== "session_inspect") return unexpected();
          return {
            ownerId, managedBuilds: true, buildWorkerAvailable: true, projectIds: [],
            can: { read: true, write: true, projectBuild: true, projectBuildRead: true } } as T;
        }, upload: unexpected, download: unexpected, cancel: unexpected } });
    expect(process.exitCode).toBe(1);
    expect(calls).toEqual(["session_inspect"]);
  } finally { process.exitCode = previous ?? 0; } });

beforeEach(async () => {
  root = await mkdtemp(path.join(tmpdir(), "konae-reviewed-release-"));
  await mkdir(path.join(root, "app/empty"), { recursive: true });
  await writeFile(path.join(root, "app/index.html"), source["index.html"]);
  await writeFile(path.join(root, "app/asset.bin"), Buffer.from([255]));
  await writeFile(path.join(root, "konae.json"), JSON.stringify(settings));
  await mkdir(path.join(root, "dist"));
  await writeFile(path.join(root, "dist/index.html"), "stale output");
});
afterEach(() => rm(root, { force: true, recursive: true }));

async function installation() {
  const { id, name, slug, manifest, visibility, modules, signupPolicy, contactEmail, signInMethods } = settings;
  const snapshot = {
    id, name, slug, manifest: { ...manifest, visibility }, updatedAt: 123,
    files: source, encodings: { "asset.bin": "base64" as const }, directories: ["empty"],
    initialSettings: { modules, signupPolicy, contactEmail, signInMethods } };
  const expected = await freezeCandidate(snapshot, { ownerId, modules: {}, baseRevision: 0 });
  const result = { candidateDigest: expected.candidateDigest, buildRef: review.buildRef, artifactDigest, inputDigest };
  const plan = { ...result, planId: "plan", projectId, firstRelease: true, expectedSourcesRevision: 0, expectedRevision: 1, expiresAt: Date.now() + 60_000, schema };
  const receipt = { ...result, projectId, id: "deployment", artifactVersion: "v1", url: "http://app.example.test" };
  const calls: string[] = [];
  const state = { active: false, loseReply: false, denyRead: false, transportDown: false, canPublish: true, savedCandidateDigest: null as string | null };
  const client = {
    async call<T>(name: string, args: Record<string, unknown> = {}) {
      calls.push(name);
      const project = { id, name, slug, manifest };
      let reply: unknown;
      switch (name) {
        case "session_inspect": reply = { ownerId, can: { publish: state.canPublish, read: true }, managedBuilds: true };
          break;
        case "project_inspect":
          reply = { project, sourcesRevision: state.active ? 1 : 0, deployment: state.active ? receipt : null, savedCandidateDigest: state.savedCandidateDigest };
          break;
        case "modules_read": expect(args.projectId).toBe(receipt.id);
          reply = { projectId: receipt.id, modules: { auth: { state: { on: true }, current: {} } } };
          break;
        case "release_plan":
          expect(Object.keys(args).sort()).toEqual(["buildRef", "candidateDigest", "observedSourcesRevision", "projectId", "reviewedArtifactDigest"]);
          if (args.candidateDigest !== result.candidateDigest) throw new McpError("The reviewed candidate differs from the build.", 200, undefined, true);
          reply = plan;
          break;
        case "release_apply": expect(args).toEqual({ planId: "plan", confirmSchema: "confirm" });
          if (state.transportDown) throw Error("offline");
          state.active = true;
          if (state.loseReply) throw Error("connection lost after activation");
          reply = receipt;
          break;
        case "release_read": expect(args).toEqual({ projectId, planId: "plan" });
          if (state.denyRead) throw Error("read unavailable");
          reply = { projectId, planId: "plan", receipt: state.active ? receipt : null, sourcesRevision: state.active ? 1 : null };
          break;
        default: throw Error(`Unexpected ${name}`);
      }
      return reply as T;
    } };
  const warnings: string[] = [];
  const request = { root, installation: "https://example.test", projectId, review, client, warn: (line: string) => warnings.push(line), confirm: async () => true };
  return { request, state, calls, expected, warnings, receipt };
}

test("plans from app files, empty directories, binary bytes and first-release settings while ignoring stale dist", async () => {
  const { request, calls, expected } = await installation();
  const report = await publishManagedLocal({ ...request, planOnly: true });
  expect(report).toMatchObject({ artifactDigest, sourceDigest: expected.sourceDigest, plan: { candidateDigest: expected.candidateDigest, inputDigest } });
  expect(calls).toEqual(["session_inspect", "project_inspect", "release_plan"]);
  expect(await stat(path.join(root, ".konae")).catch(() => null)).toBeNull();
  expect(await readFile(path.join(root, "dist/index.html"), "utf8")).toBe("stale output");
});

test("rechecks the folder, permissions and lock before accepting the review", async () => {
  const { request, calls, state } = await installation();
  state.canPublish = false;
  await expect(publishManagedLocal(request)).rejects.toThrow("access");
  expect(calls).toEqual(["session_inspect"]);
  state.canPublish = true;
  await writeFile(path.join(root, "app/package-lock.json"), "{}");
  await expect(publishManagedLocal(request)).rejects.toThrow("reviewed candidate");
  expect(calls).not.toContain("release_apply");
});

test("changes to folder settings during confirmation require a new review", async () => {
  const { request, calls } = await installation();
  await expect(publishManagedLocal({ ...request, confirm: async () => {
    await writeFile(path.join(root, "konae.json"), JSON.stringify({ ...settings, signupPolicy: { mode: "open" } }));
    return true;
  } })).rejects.toThrow("draft or its settings changed");
  expect(calls).not.toContain("release_apply");
});

test("a later invocation recovers the confirmed plan after both apply response and read-back were lost", async () => {
  const { request, state, calls, expected, receipt } = await installation();
  state.loseReply = state.denyRead = true;
  await expect(publishManagedLocal(request)).rejects.toBeInstanceOf(ReleaseOutcomeUnknown);
  expect(await stat(path.join(root, ".konae/published.json")).catch(() => null)).toBeNull();
  calls.length = 0;
  state.denyRead = false;
  state.canPublish = false;
  expect(await publishManagedLocal(request)).toMatchObject(receipt);
  expect(calls).toEqual(["session_inspect", "release_read"]);
  const marker = JSON.parse(await readFile(path.join(root, ".konae/source-revision.json"), "utf8"));
  expect(marker).toMatchObject({ installation: "https://example.test/mcp", projectId, sourcesRevision: 1, sourceDigest: expected.sourceDigest });
  expect(JSON.parse(await readFile(path.join(root, ".konae/published.json"), "utf8"))).toEqual(receipt);
});

test("a retry after failed delivery reads the pending plan, reconfirms schema and applies the same ID", async () => {
  const { request, state, calls } = await installation();
  state.transportDown = true;
  await expect(publishManagedLocal(request)).rejects.toBeInstanceOf(ReleaseOutcomeUnknown);
  calls.length = 0;
  state.transportDown = false;
  await publishManagedLocal(request);
  expect(calls).toEqual(["session_inspect", "release_read", "project_inspect", "release_apply", "release_read"]);
});

test("recovering a historical release preserves the marker and receipt of a subsequent release", async () => {
  const { request, state, receipt } = await installation();
  state.denyRead = true;
  await expect(publishManagedLocal(request)).rejects.toBeInstanceOf(ReleaseOutcomeUnknown);
  state.denyRead = false;

  const buildRef = "next-build";
  const candidate = await readManagedCandidate(root, request.client, projectId, ownerId);
  await writeFile(path.join(root, ".konae/source-revision.json"), JSON.stringify({
...sourceRevisionScope(request.installation, projectId), sourcesRevision: 1 }));
  const newer = { ...receipt, buildRef, candidateDigest: candidate.candidate.candidateDigest, artifactVersion: "v2" };
  await publishManagedLocal({
    ...request, review: { ...review, buildRef },
    client: {
      async call<T>(tool: string, args?: Record<string, unknown>) {
        if (tool === "release_plan") return {
...newer, planId: "next-plan", expectedSourcesRevision: 1, expiresAt: Date.now() + 60_000 } as T;
        if (tool === "release_apply") return newer as T;
        if (tool === "release_read") return { projectId, planId: "next-plan", receipt: newer, sourcesRevision: 2 } as T;
        return request.client.call<T>(tool, args);
      } } });
  expect(await publishManagedLocal(request)).toMatchObject(receipt);
  expect(JSON.parse(await readFile(path.join(root, ".konae/source-revision.json"), "utf8"))).toMatchObject({ sourcesRevision: 2 });
  expect(JSON.parse(await readFile(path.join(root, ".konae/published.json"), "utf8"))).toEqual(newer);
});

test("managed candidates track asset paths and contents separately from app sources", async () => {
  const { request } = await installation();
  const read = () => readManagedCandidate(root, request.client, projectId, ownerId);
  const original = await read();
  await mkdir(path.join(root, "assets"));
  const empty = await read();
  expect(empty.candidate.candidateDigest).not.toBe(original.candidate.candidateDigest);
  const file = path.join(root, "assets/data.txt");
  await writeFile(file, "first");
  const first = await read();
  expect(first.candidate.project.assetsDigest).toBe(first.assets!.digest);
  await writeFile(file, "later");
  const changed = await read();
  expect(changed.candidate.sourceDigest).toBe(first.candidate.sourceDigest);
  expect(changed.candidate.candidateDigest).not.toBe(first.candidate.candidateDigest);
});

test("republishing freezes live module states and omits the folder's first-release options", async () => {
  const { request, state } = await installation();
  state.active = true;
  const { candidate } = await readManagedCandidate(root, request.client, projectId, ownerId);
  expect(candidate.baseRevision).toBe(1);
  expect(candidate.modules).toEqual({ auth: { on: true } });
  expect(candidate.project.initialSettings).toBeUndefined();
});

test("refuses a stale or unscoped folder unless it matches the exact saved candidate", async () => {
  const { request, state, calls } = await installation();
  state.active = true;
  const read = () => readManagedCandidate(root, request.client, projectId, ownerId, { installation: request.installation });
  const marker = path.join(root, ".konae/source-revision.json");
  await mkdir(path.dirname(marker), { recursive: true });
  await writeFile(marker, JSON.stringify({ ...sourceRevisionScope("https://another.test", projectId), sourcesRevision: 1 }));
  await expect(read()).rejects.toThrow("no source revision for this installation");
  await writeFile(marker, JSON.stringify({ ...sourceRevisionScope(request.installation, projectId), sourcesRevision: 0 }));
  await expect(read()).rejects.toThrow("based on source revision 0");
  await expect(publishManagedLocal(request)).rejects.toThrow("based on source revision 0");
  expect(calls).not.toContain("release_plan");
  const { candidate } = await readManagedCandidate(root, request.client, projectId, ownerId);
  state.savedCandidateDigest = candidate.candidateDigest;
  await expect(read()).resolves.toMatchObject({ candidate: { baseRevision: 1, candidateDigest: candidate.candidateDigest } });
  await writeFile(marker, JSON.stringify({ ...sourceRevisionScope(request.installation, projectId), sourcesRevision: 1 }));
  await expect(read()).resolves.toMatchObject({ candidate: { baseRevision: 1 } });
});

test("records the physical directories captured at publication planning", async () => {
  await mkdir(path.join(root, "app/public"), { recursive: true });
  await writeFile(path.join(root, "app/public/value.txt"), "reviewed");
  const captured = await fingerprintSourceTree(await readSourceTree(path.join(root, "app")));
  const { request, state, receipt } = await installation();
  const { candidate } = await readManagedCandidate(root, request.client, projectId, ownerId);
  const exact = { ...receipt, candidateDigest: candidate.candidateDigest };
  await publishManagedLocal({ ...request, client: {
    async call<T>(tool: string, args?: Record<string, unknown>) {
      if (tool === "release_plan") return { ...exact, planId: "plan", expectedSourcesRevision: 0, expiresAt: Date.now() + 60_000 } as T;
      if (tool === "release_apply") {
        await writeFile(path.join(root, "app/public/value.txt"), "later edit");
        state.active = true;
        return exact as T;
      }
      if (tool === "release_read") return { projectId, planId: "plan", receipt: exact, sourcesRevision: 1 } as T;
      return request.client.call<T>(tool, args);
    } } });
  const marker = JSON.parse(await readFile(path.join(root, ".konae/source-revision.json"), "utf8"));
  expect(marker).toMatchObject({ sourcesRevision: 1, ...captured });
  expect(await readFile(path.join(root, "app/public/value.txt"), "utf8")).toBe("later edit");
});

test("konae publish selects the reviewed reference before touching the local builder", async () => {
  await writeFile(path.join(root, "package.json"), '{"scripts":{"build":"exit 64"}}');
  const { request, calls } = await installation();
  const server = Bun.serve({
    hostname: "127.0.0.1", port: 0, async fetch(input) { const rpc = await input.json();
      if (rpc.method === "notifications/initialized") return new Response(null, { status: 202 });
      const reply = (result: unknown) => Response.json({ jsonrpc: "2.0", id: rpc.id, result });
      if (rpc.method === "initialize") return reply({ protocolVersion: "2025-11-25" });
      try {
        const value = await request.client.call(rpc.params.name, rpc.params.arguments);
        return reply({ content: [], structuredContent: { result: value } });
      } catch (error) { return reply({ isError: true, content: [{ type: "text", text: String(error) }] }); } },
  });
  const publish = async (...flags: string[]) => {
    const child = Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "konae.ts"), "publish", "--dir", root, "--url", server.url.origin, ...flags], {
      env: {...process.env, KONAE_MCP_TOKEN: "local-test" }, stdout: "pipe", stderr: "pipe", stdin: "ignore" });
    const [exit, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
    return { exit, stdout, stderr };
  };
  try {
    const flags = ["--build-ref", review.buildRef, "--reviewed-artifact-digest", artifactDigest];
    const missing = await publish();
    expect(missing.exit).toBe(1);
    expect(missing.stderr).toContain("--build-ref");
    expect(calls).toEqual(["session_inspect"]);
    const partial = await publish("--build-ref", review.buildRef);
    expect(partial.exit).toBe(1);
    expect(partial.stderr).toContain("--reviewed-artifact-digest");
    const planned = await publish(...flags, "--plan", "--json");
    expect(planned.exit, planned.stderr).toBe(0);
    expect(JSON.parse(planned.stdout)).toMatchObject({ artifactDigest, plan: { buildRef: review.buildRef, inputDigest } });
    expect(calls).not.toContain("release_apply");
    const published = await publish(...flags, "--confirm-schema", schema.confirmation);
    expect(published.exit, published.stderr).toBe(0);
    expect(published.stdout).toContain("http://app.example.test");
    expect(calls.slice(-2)).toEqual(["release_apply", "release_read"]);
    expect(await readFile(path.join(root, "dist/index.html"), "utf8")).toBe("stale output");
  } finally { server.stop(true); } });

test("two publishers racing in the same folder can send only the plan that acquired its journal entry", async () => {
  const { request, calls } = await installation();
  const confirmed = Promise.withResolvers<void>();
  const finishApply = Promise.withResolvers<void>();
  let confirmations = 0;
  const race = { ...request, async confirm() { if (++confirmations === 2) confirmed.resolve(); await confirmed.promise; return true; },
    client: {
      async call<T>(name: string, args: Record<string, unknown> = {}) {
        if (name === "release_apply") await finishApply.promise;
        return request.client.call<T>(name, args);
      } } };
  const publications = [publishManagedLocal(race), publishManagedLocal(race)];
  try {
    await expect(Promise.race(publications)).rejects.toThrow("Another publish recorded a plan");
  } finally {
    finishApply.resolve();
  }
  const outcomes = await Promise.allSettled(publications);
  expect(outcomes.filter(item => item.status === "fulfilled")).toHaveLength(1);
  expect(calls.filter(name => name === "release_apply")).toHaveLength(1);
});
