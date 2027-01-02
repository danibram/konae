import { afterAll, beforeAll, expect, test } from "bun:test";
import { existsSync } from "node:fs";
import { mkdir, mkdtemp, readFile, readdir, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { createTar } from "../src/lib/tar";
import { dataEntries, type FolderEntry } from "../src/lib/app-folder";
import { folderArchiveEntries } from "../src/lib/export-project-inventory";
import { readAppFolder, sourcesPayload } from "../src/lib/import-folder";
import { applyReviewedPlan, type ReviewedReleasePlan } from "../src/deployments/release";
import type { PackageManifest } from "../src/lib/portable-package";
import { McpClient, checksum, type Transfer } from "../src/mcp/client";
import { account, appFetch, buildKernel, release, runtime, setSignupPolicy, startKernel, type Kernel } from "./kernel-harness";
import { compileRegistryFixture, create, inspect, projectFixture, reviewed, save } from "./fixtures/managed-release/build";
import { pullLocal } from "../scripts/pull";
import { readManagedCandidate } from "../scripts/managed-release";

const wasmRunner = process.env.KONAE_FUNCTIONS_RUNNER ?? "/usr/local/lib/konae/functions-runner-wasm";
const preparer = process.env.KONAE_FUNCTIONS_PREPARER ?? "/usr/local/lib/konae/functions-prepare";
const wasm = process.env.KONAE_FUNCTIONS_RUNNER_KIND !== "deno" && existsSync(wasmRunner) && existsSync(preparer);
const denoRunner = process.env.KONAE_FUNCTIONS_RUNNER_KIND === "deno" && process.env.KONAE_FUNCTIONS_RUNNER
  || path.resolve("kernel-rs/functions-runner/target/release/konae-functions-runner");
const runner = wasm ? wasmRunner : existsSync(denoRunner) ? denoRunner : undefined;
const kind = wasm ? "wasm" : "deno";
let root: string;
let source: Kernel;
let target: Kernel;
type Receipt = { id: string; hostname: string; artifactVersion: string };
type Reviewed = Awaited<ReturnType<typeof reviewed>>;
type Plan = { planId: string; expectedRevision: number; expectedSourcesRevision: number };

beforeAll(async () => {
  if (process.env.KONAE_FUNCTIONS_RUNNER_KIND === "wasm" && !wasm) {
    throw Error("Set KONAE_FUNCTIONS_RUNNER and KONAE_FUNCTIONS_PREPARER to the installed Wasm binaries.");
  }
  await buildKernel();
  await compileRegistryFixture();
  root = await mkdtemp(path.join(tmpdir(), "konae-managed-release-"));
  const port = Number(process.env.KONAE_MANAGED_RELEASE_TEST_PORT) || 23000 + 2 * Math.floor(Math.random() * 2000);
  async function boot(name: string, port: number) {
    if (wasm) await mkdir(path.join(root, name, "wasm-cache"), { recursive: true, mode: 0o700 });
    return startKernel({ port, data: path.join(root, name), setupKey: "managed-release-fixture", ownerEmail: `owner@${name}.test`, env: {
      KONAE_MANAGED_BUILDS: "1", ...(runner ? { KONAE_FUNCTIONS_RUNNER: runner, KONAE_FUNCTIONS_RUNNER_KIND: kind,
        KONAE_FUNCTIONS_DEVELOPMENT: "1", KONAE_FUNCTIONS_TIMEOUT_MS: "10000" } : {}),
...(wasm ? { KONAE_FUNCTIONS_PREPARER: preparer, KONAE_FUNCTIONS_WASM_CACHE: path.join(root, name, "wasm-cache") } : {}) } });
  }
  source = await boot("source", port);
  target = await boot("destination", port + 1);
}, 300_000);

afterAll(async () => { await Promise.all([source?.stop(), target?.stop()]); if (root) await rm(root, { recursive: true, force: true }); });

async function plan(build: Reviewed, revision = build.args.observedSourcesRevision) {
  const planned = await source.owner.call<Plan>("release_plan", { ...build.args, observedSourcesRevision: revision });
  expect(planned).toMatchObject({ ...build.identity, expectedSourcesRevision: revision });
  return planned;
}

async function apply(kernel: Kernel, planId: string) {
  return kernel.owner.call<Receipt>("release_apply", { planId });
}

function readReceipt(kernel: Kernel, projectId: string, planId: string) {
  return kernel.owner.call<{ receipt: Receipt | null }>("release_read", { projectId, planId });
}

async function page(kernel: Kernel, receipt: Receipt) {
  const response = await appFetch(kernel, receipt.hostname, "/");
  expect(response.status).toBe(200);
  return new Uint8Array(await response.arrayBuffer());
}

async function openReview(build: Reviewed) {
  const { projectId, buildRef, candidateDigest, reviewedArtifactDigest } = build.args;
  const opened = await source.owner.call<{ url: string; expiresAt: number }>("project_build_review", {
    projectId, buildRef, candidateDigest, reviewedArtifactDigest });
  expect(opened).toMatchObject({ buildRef, candidateDigest, reviewedArtifactDigest });
  expect(opened.expiresAt).toBeGreaterThan(Date.now());
  const url = new URL(opened.url);
  expect(url.hostname.endsWith(".review.localhost")).toBe(true);
  const response = await appFetch(source, url.hostname, url.pathname);
  expect(response.status).toBe(200);
  expect(new Uint8Array(await response.arrayBuffer())).toEqual(build.artifacts.files["dist/index.html"]);
  return url;
}

test("two confirmations of one reviewed plan activate once and recover the same receipt", async () => {
  const project = projectFixture("managed_replay", "reviewed generation");
  await create(source, project);
  const old = structuredClone(project);
  old.files["public/deleted.txt"] = "previous draft";
  await save(source, old, 0);
  const build = await reviewed(source, project);
  await openReview(build);
  const revision = await save(source, project, 1);
  const planned = await plan(build, revision);
  expect((await readReceipt(source, project.id, planned.planId)).receipt).toBeNull();
  const confirm = () => apply(source, planned.planId);
  const disconnected = new McpClient(source.owner.endpoint, { fetch: async (url, init) => {
    const headers = new Headers(init?.headers);
    headers.set("cookie", source.ownerCookie);
    const response = await fetch(url, { ...init, headers });
    if (JSON.parse(String(init?.body)).params?.name === "release_apply") {
      const completed = await response.json();
      expect(completed.result.structuredContent.result).toMatchObject(build.identity);
      throw new Error("Fixture dropped the completed release reply");
    }
    return response;
  } });
  await disconnected.connect();
  const [first] = await Promise.all([confirm(),
    expect(disconnected.call("release_apply", { planId: planned.planId })).rejects.toThrow("Fixture dropped the completed release reply")]);
  expect(first).toMatchObject(build.identity);
  expect((await readReceipt(source, project.id, planned.planId)).receipt).toEqual(first);
  expect(await inspect(source, project.id)).toMatchObject({ revision: planned.expectedRevision + 1, sourcesRevision: revision + 1,
    deployment: { artifactVersion: first.artifactVersion } });
  expect(await page(source, first)).toEqual(build.artifacts.files["dist/index.html"]);
  expect((await appFetch(source, first.hostname, "/deleted.txt")).status).toBe(404);
  const { folder } = await exportFolder(source, project.id);
  expect(folder.sources.files).not.toHaveProperty("public/deleted.txt");
  expect(folder.dist).not.toHaveProperty("deleted.txt");
  await source.stop();
  await source.start();
  expect((await readReceipt(source, project.id, planned.planId)).receipt).toEqual(first);
  expect(await confirm()).toEqual(first);
}, 120_000);

test("confirms a reviewed release after a later draft save", async () => {
  const project = projectFixture("managed_receipt", "published version");
  await create(source, project);
  const build = await reviewed(source, project);
  const planned = await source.owner.call<ReviewedReleasePlan>("release_plan", build.args);
  const base = planned.expectedSourcesRevision;
  const client = {
    async call<T>(tool: string, args?: Record<string, unknown>) {
      const response = await source.owner.call<T>(tool, args);
      if (tool === "release_apply") {
        const draft = projectFixture(project.id, "new draft");
        delete draft.initialSettings;
        await save(source, draft, base + 1);
      }
      return response;
    } };
  const outcome = await applyReviewedPlan(client, planned, {
    readCurrent: async () => ({ candidateDigest: planned.candidateDigest, observedSourcesRevision: base }), confirm: async () => true });
  expect(outcome).toMatchObject({ sourcesRevision: base + 1, receipt: build.identity });
  const live = await inspect(source, project.id);
  expect(live).toMatchObject({ sourcesRevision: base + 2, deployment: { artifactVersion: outcome.receipt.artifactVersion } });
  expect(await page(source, outcome.receipt)).toEqual(build.artifacts.files["dist/index.html"]);
}, 90_000);

test("two candidates on the same base compete for one activation", async () => {
  const a = projectFixture("managed_competing", "A");
  const b = projectFixture(a.id, "B");
  await create(source, a);
  const builds = [await reviewed(source, a), await reviewed(source, b)];
  const plans = await Promise.all(builds.map(build => plan(build)));
  const results = await Promise.allSettled(plans.map(p => apply(source, p.planId)));
  expect(results.filter(result => result.status === "fulfilled")).toHaveLength(1);
  const winner = results.findIndex(result => result.status === "fulfilled");
  const other = 1 - winner;
  expect(results[other]).toMatchObject({ status: "rejected" });
  const refused = results[other];
  if (refused.status === "rejected") expect(String(refused.reason)).toMatch(/revision changed/i);
  const receipt = (await readReceipt(source, a.id, plans[winner].planId)).receipt!;
  expect(receipt).toMatchObject(builds[winner].identity);
  expect(await page(source, receipt)).toEqual(builds[winner].artifacts.files["dist/index.html"]);
  expect((await readReceipt(source, a.id, plans[other].planId)).receipt).toBeNull();
  expect(await inspect(source, a.id)).toMatchObject({ revision: plans[winner].expectedRevision + 1, deployment: { artifactVersion: receipt.artifactVersion } });
}, 90_000);

test("planning checks the reviewed digests and refuses the stale client dist", async () => {
  const project = projectFixture("managed_digest", "reviewed output");
  await create(source, project);
  const build = await reviewed(source, project);
  for (const [field, reason] of [["candidateDigest", /candidate/i], ["reviewedArtifactDigest", /artifact digest/i]] as const) {
    await expect(source.owner.call("release_plan", { ...build.args, [field]: "0".repeat(64) })).rejects.toThrow(reason);
  }
  const stale = { project, visibility: "public", artifact: { version: 1, entrypoint: "index.html", files: { "index.html": "<main>stale client dist</main>" } } };
  await expect(release(source.owner, stale, project.id)).rejects.toThrow(/reviewed buildRef/i);
  expect((await inspect(source, project.id)).deployment).toBeNull();
  const planned = await plan(build);
  const receipt = await apply(source, planned.planId);
  expect((await readReceipt(source, project.id, planned.planId)).receipt).toEqual(receipt);
  expect(await page(source, receipt)).toEqual(build.artifacts.files["dist/index.html"]);
}, 90_000);

test("references and publish grants belong to their project", async () => {
  const a = projectFixture("managed_scope_a", "first project");
  const b = projectFixture("managed_scope_b", "granted project");
  await create(source, a);
  await create(source, b);
  const first = await reviewed(source, a);
  const planned = await plan(first);
  await expect(source.owner.call("release_plan", { ...first.args, projectId: b.id })).rejects.toThrow("Build reference not found");
  const grant = await source.owner.call<{ token: string; tokenId: string }>("token_create", { scopes: ["publish"], projectIds: [b.id], ttlSeconds: 600 });
  const list = await source.owner.call<{ credentials: { tokenId: string }[] }>("tokens_list");
  expect(list.credentials.some(item => item.tokenId === grant.tokenId)).toBe(true);
  const publisher = new McpClient(source.owner.endpoint, { token: grant.token });
  expect(await publisher.call("session_inspect")).toMatchObject({ can: { publish: true }, projectIds: [b.id] });
  await expect(publisher.call("release_plan", first.args)).rejects.toThrow("outside this token's grants");
  await expect(publisher.call("release_apply", { planId: planned.planId })).rejects.toThrow("outside this token's grants");
  expect((await readReceipt(source, a.id, planned.planId)).receipt).toBeNull();
  expect((await inspect(source, a.id)).deployment).toBeNull();
  const second = await reviewed(source, b);
  const allowed = await publisher.call<Plan>("release_plan", second.args);
  expect(allowed).toMatchObject(second.identity);
  await publisher.call("release_apply", { planId: allowed.planId });
  expect((await readReceipt(source, b.id, allowed.planId)).receipt).toMatchObject(second.identity);
}, 60_000);

test("the public CLI publishes the reviewed bytes while the folder has a stale dist", async () => {
  const project = projectFixture("managed_cli", "page from the reviewed build");
  const directory = await mkdtemp(path.join(root, "cli-"));
  await mkdir(path.join(directory, "app"));
  project.files["public/message.txt"] = "original";
  for (const [file, contents] of Object.entries(project.files)) {
    const target = path.join(directory, "app", file);
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, contents);
  }
  const settings = { id: project.id, name: project.name, slug: project.slug, visibility: project.manifest.visibility,
    manifest: project.manifest, modules: project.initialSettings!.modules };
  await writeFile(path.join(directory, "konae.json"), JSON.stringify(settings));
  await create(source, project);
  const build = await reviewed(source, project);
  const dist = path.join(directory, "dist");
  await mkdir(dist);
  const local = path.join(dist, "index.html");
  const stale = "<main>stale local dist</main>";
  await writeFile(local, stale);
  await writeFile(path.join(directory, "package.json"), JSON.stringify({ scripts: { build: "exit 79" } }));
  const before = await stat(local, { bigint: true });
  const grant = await source.owner.call<{ token: string; tokenId: string }>("token_create", {
    scopes: ["read", "publish"], projectIds: [project.id], ttlSeconds: 600 });
  const list = await source.owner.call<{ credentials: { tokenId: string }[] }>("tokens_list");
  expect(list.credentials.some(item => item.tokenId === grant.tokenId)).toBe(true);
  async function cli(review: Reviewed = build, ...args: string[]) {
    const command = Bun.spawn([process.execPath, "scripts/konae.ts", "publish", "--dir", directory, "--url", source.url,
      "--build-ref", review.args.buildRef, "--reviewed-artifact-digest", review.args.reviewedArtifactDigest, ...args], {
      env: { PATH: process.env.PATH, KONAE_MCP_TOKEN: grant.token }, stdout: "pipe", stderr: "pipe" });
    const [exit, stdout, stderr] = await Promise.all([command.exited, new Response(command.stdout).text(), new Response(command.stderr).text()]);
    if (exit !== 0) throw Error(`CLI publish exited with ${exit}. ${stderr}`);
    return stdout.trim();
  }
  const report = JSON.parse(await cli(build, "--plan", "--json"));
  expect(report.plan).toMatchObject(build.identity);
  expect((await inspect(source, project.id)).deployment).toBeNull();
  const url = new URL(await cli());
  const current = await inspect(source, project.id);
  expect(current).toMatchObject({ revision: report.plan.expectedRevision + 1, deployment: { hostname: url.hostname } });
  const published = await page(source, { id: project.id, ...current.deployment! });
  const reviewedPage = build.artifacts.inventory.find(entry => entry.path === "dist/index.html")!;
  expect(await checksum(published)).toBe(reviewedPage.sha256);
  expect(await readdir(dist)).toEqual(["index.html"]);
  expect(await readFile(local, "utf8")).toBe(stale);
  const after = await stat(local, { bigint: true });
  expect([after.ino, after.mtimeNs]).toEqual([before.ino, before.mtimeNs]);

  const { initialSettings: _, ...draft } = project;
  const editor = { ...draft, files: { ...draft.files, "public/message.txt": "saved in editor" } };
  const revision = await save(source, editor, current.sourcesRevision);
  const staleBuild = await reviewed(source, draft);
  expect(staleBuild.args.observedSourcesRevision).toBe(revision);
  await expect(cli(staleBuild)).rejects.toThrow("Run konae pull");
  expect((await inspect(source, project.id)).sourcesRevision).toBe(revision);

  await rm(path.join(directory, "package.json"));
  const remote = Bun.spawn([process.execPath, "scripts/konae.ts", "build", "--remote", "--dir", directory, "--url", source.url, "--jsonl"], {
    env: { PATH: process.env.PATH, KONAE_MCP_TOKEN: grant.token }, stdout: "pipe", stderr: "pipe" });
  const output = await new Response(remote.stdout).text();
  expect(await remote.exited).toBe(1);
  expect(output).toContain("Run konae pull");
  const pulled = await pullLocal(directory, source.owner, source.url, project.id);
  expect(pulled).toMatchObject({ sourcesInstalled: true, sourcesRevision: revision });
  expect(await readFile(path.join(directory, "app/public/message.txt"), "utf8")).toBe("saved in editor");
}, 60_000);

test("the first remote build can use the exact saved draft of a new editor project", async () => {
  const { initialSettings: _, ...project } = projectFixture("managed_editor_draft", "editor draft");
  const upload = await source.owner.upload(new TextEncoder().encode(JSON.stringify(project)));
  try {
    await source.owner.call("project_create", {
      projectId: project.id, name: project.name, slug: project.slug, manifest: project.manifest, sourcesTransferId: upload.transferId });
  } finally {
    await source.owner.cancel(upload.transferId);
  }
  const directory = await mkdtemp(path.join(root, "first-draft-"));
  await mkdir(path.join(directory, "app"));
  for (const [file, contents] of Object.entries(project.files)) await writeFile(path.join(directory, "app", file), contents);
  await writeFile(path.join(directory, "konae.json"), JSON.stringify({
    id: project.id, name: project.name, slug: project.slug, visibility: project.manifest.visibility, manifest: project.manifest }));
  const { ownerId } = await source.owner.call<{ ownerId: string }>("session_inspect");
  const read = () => readManagedCandidate(directory, source.owner, project.id, ownerId, { installation: source.url });
  await expect(read()).resolves.toMatchObject({ candidate: { projectId: project.id, baseRevision: 1 } });
  await writeFile(path.join(directory, "app/index.html"), "<main>different folder</main>");
  await expect(read()).rejects.toThrow("Open the saved draft in the editor");
  expect(await inspect(source, project.id)).toMatchObject({ deployment: null, sourcesRevision: 1 });
}, 60_000);

test("a plan created before managed publication is enabled expires on policy change", async () => {
  const project = projectFixture("managed_policy", "client output");
  await target.stop();
  target.env.KONAE_MANAGED_BUILDS = "0";
  let planId: string;
  try {
    await target.start();
    await create(target, project);
    const payload = { project, visibility: "public", initialModules: project.initialSettings?.modules, artifact: { version: 1, entrypoint: "index.html", files: { "index.html": "<main>client output</main>" } } };
    const transfer = await target.owner.upload(new TextEncoder().encode(JSON.stringify(payload)), project.id);
    expect(await target.owner.call("transfer_status", { transferId: transfer.transferId })).toMatchObject({ complete: true, sha256: transfer.sha256 });
    const planned = await target.owner.call<Plan>("release_plan", { transferId: transfer.transferId, observedSourcesRevision: 0 });
    planId = planned.planId;
    expect((await readReceipt(target, project.id, planId)).receipt).toBeNull();
  } finally {
    await target.stop();
    target.env.KONAE_MANAGED_BUILDS = "1";
    await target.start();
  }
  expect(await target.owner.call("session_inspect")).toMatchObject({ managedBuilds: true });
  await expect(apply(target, planId)).rejects.toThrow(/publication policy changed/i);
  expect((await readReceipt(target, project.id, planId)).receipt).toBeNull();
  expect((await inspect(target, project.id)).deployment).toBeNull();
}, 60_000);

test("saving the candidate twice, editing its lock or changing access invalidates review", async () => {
  const project = projectFixture("managed_revision", "original");
  await create(source, project);
  const first = await reviewed(source, project);
  const firstPlan = await plan(first);
  const active = await apply(source, firstPlan.planId);
  expect((await readReceipt(source, project.id, firstPlan.planId)).receipt).toEqual(active);
  const draft = projectFixture(project.id, "replacement");
  delete draft.initialSettings;
  const next = await reviewed(source, draft);
  const saved = await save(source, draft, next.args.observedSourcesRevision);
  const pending = await plan(next, saved);
  const repeated = await save(source, draft, saved);
  await expect(apply(source, pending.planId)).rejects.toThrow(/sources changed/i);
  await expect(plan(next, repeated)).rejects.toThrow(/sources changed/i);
  let revision = repeated;
  for (const change of ["lock", "access"]) {
    const rebuilt = await reviewed(source, draft);
    const pending = await plan(rebuilt);
    if (change === "lock") draft.files["package-lock.json"] = JSON.stringify({ lockfileVersion: 3, packages: {} });
    else draft.manifest.visibility = "private";
    revision = await save(source, draft, revision);
    await expect(apply(source, pending.planId)).rejects.toThrow(/sources changed/i);
    expect((await readReceipt(source, project.id, pending.planId)).receipt).toBeNull();
  }
  expect(await page(source, active)).toEqual(first.artifacts.files["dist/index.html"]);
}, 90_000);

test("a module change invalidates a reviewed plan", async () => {
  const project = projectFixture("managed_modules", "first");
  await create(source, project);
  const first = await reviewed(source, project);
  const initial = await plan(first);
  const active = await apply(source, initial.planId);
  expect((await readReceipt(source, project.id, initial.planId)).receipt).toEqual(active);
  delete project.initialSettings;
  project.files["index.html"] = "<main>second</main>";
  const next = await reviewed(source, project);
  const pending = await plan(next);
  const args = { projectId: project.id };
  const modules = () => source.owner.call<{ modules: { files: { state: { on: boolean } } } }>("modules_read", args);
  const expected = (await modules()).modules.files.state;
  await source.owner.call("module_set", { ...args, module: "files", on: !expected.on, expected });
  expect((await modules()).modules.files.state.on).toBe(!expected.on);
  await expect(apply(source, pending.planId)).rejects.toThrow(/settings changed/i);
  expect((await readReceipt(source, project.id, pending.planId)).receipt).toBeNull();
  expect(await page(source, active)).toEqual(first.artifacts.files["dist/index.html"]);
}, 90_000);

async function exportFolder(kernel: Kernel, projectId: string) {
  const exported = await kernel.owner.call<{ folder: Transfer; downloads: Record<string, Transfer>; manifest: PackageManifest }>("project_export", { projectId });
  try {
    const entries: FolderEntry[] = folderArchiveEntries(await kernel.owner.download(exported.folder));
    for (const component of exported.manifest.contents) {
      const bytes = await kernel.owner.download(exported.downloads[component.name]);
      expect(await checksum(bytes)).toBe(component.sha256);
      entries.push(...dataEntries(component.name, bytes));
    }
    return { manifest: exported.manifest, folder: readAppFolder(createTar(entries)) };
  } finally { for (const transfer of Object.values(exported.downloads)) await kernel.owner.cancel(transfer.transferId); }
}

async function move(build: Reviewed, active: Receipt) {
  const writer = "writer@managed.test";
  await setSignupPolicy(source.owner, active.id, { mode: "open" });
  const cookie = await account(source, active.hostname, "signup", writer);
  const add = runtime(source, active.hostname, cookie);
  await add.call("actions_invoke", { name: "notes.add", input: { title: "before export" } });
  const list = (kernel: Kernel, receipt: Receipt, cookie: string) => runtime(kernel, receipt.hostname, cookie).call("actions_invoke", { name: "notes.list" });
  expect(await list(source, active, cookie)).toEqual([{ title: "before export" }]);
  const { folder, manifest } = await exportFolder(source, build.args.projectId);
  const project = { id: build.args.projectId, name: folder.settings.name, slug: folder.settings.slug };
  await target.owner.call("project_create", { projectId: project.id, name: project.name });
  expect((await inspect(target, project.id)).deployment).toBeNull();
  const components: Record<string, string> = {};
  try {
    for (const item of manifest.contents) {
      const bytes = folder.data[item.name]!;
      expect(await checksum(bytes)).toBe(item.sha256);
      components[item.name] = (await target.owner.upload(bytes, project.id, item.name)).transferId;
    }
    const payload = { ...sourcesPayload(folder, project, "public"), initialModules: folder.settings.modules, initialPackage: { manifest, components } };
    const imported = await release(target.owner, payload, project.id);
    const receipt = (await readReceipt(target, project.id, imported.plan.planId)).receipt!;
    expect(receipt).toMatchObject(imported.receipt);
    expect(await inspect(target, project.id)).toMatchObject({ deployment: { artifactVersion: receipt.artifactVersion } });
    expect(await page(target, receipt)).toEqual(build.artifacts.files["dist/index.html"]);
    const movedCookie = await account(target, receipt.hostname, "login", writer);
    expect(await list(target, receipt, movedCookie)).toEqual([{ title: "before export" }]);
    const peer = await account(target, receipt.hostname, "signup", "peer@managed.test");
    expect(await list(target, receipt, peer)).toEqual([]);
    const second = await exportFolder(target, project.id);
    expect(second.folder.sources.files).toEqual(folder.sources.files);
    expect(second.folder.dist).toEqual(folder.dist);
    expect(second.folder.server).toEqual(folder.server);
    return { receipt, cookie: movedCookie };
  } finally { for (const transferId of Object.values(components)) await target.owner.cancel(transferId); }
}

test("a managed app folder carries its published page, account, row and actor rule to a second installation", async () => {
  const project = projectFixture("managed_move", "published version");
  const asset = `${"a".repeat(105)}.txt`;
  project.files[`public/${asset}`] = "Long published asset";
  await create(source, project);
  const build = await reviewed(source, project);
  const planned = await plan(build);
  const active = await apply(source, planned.planId);
  expect((await readReceipt(source, project.id, planned.planId)).receipt).toEqual(active);
  project.files["index.html"] = "<main>unpublished</main>";
  delete project.initialSettings;
  await save(source, project, (await inspect(source, project.id)).sourcesRevision);
  const moved = await move(build, active);
  const exported = await exportFolder(target, project.id);
  expect(exported.folder.sources.files[`public/${asset}`]).toBe("Long published asset");
  const response = await appFetch(target, moved.receipt.hostname, `/${asset}`);
  expect(response.status).toBe(200);
  expect(await response.text()).toBe("Long published asset");
}, 120_000);

test.skipIf(!runner)(`the ${kind} handler serves the reviewed ESM before and after transfer`, async () => {
  const handler = 'export function handle() { return new Response("member response"); }';
  const project = projectFixture("managed_handler", "handler page", handler);
  await create(source, project);
  const build = await reviewed(source, project);
  const review = await openReview(build);
  expect((await appFetch(source, review.hostname, "/api/member")).status).toBe(401);
  const password = new URLSearchParams(review.hash.slice(1)).get("reviewPassword");
  expect(password).toBeTruthy();
  const login = await appFetch(source, review.hostname, "/_konae/auth/login", { method: "POST",
    body: JSON.stringify({ email: "review@example.invalid", password }) });
  expect(login.status).toBe(200);
  const cookie = login.headers.get("set-cookie")!.split(";")[0];
  const preview = await appFetch(source, review.hostname, "/api/member", { headers: { cookie } });
  expect(preview.status).toBe(200);
  expect(await preview.text()).toBe("member response");
  const planned = await plan(build);
  const active = await apply(source, planned.planId);
  expect((await readReceipt(source, project.id, planned.planId)).receipt).toEqual(active);
  const call = async (kernel: Kernel, receipt: Receipt, cookie: string) => {
    expect((await appFetch(kernel, receipt.hostname, "/api/member")).status).toBe(401);
    const response = await appFetch(kernel, receipt.hostname, "/api/member", { headers: { cookie } });
    expect(response.status).toBe(200);
    expect(await response.text()).toBe("member response");
    const exported = await exportFolder(kernel, project.id);
    expect(exported.folder.server!["member.mjs"]).toEqual(build.artifacts.files["server/member.mjs"]);
    expect(exported.folder.server!["manifest.json"]).toEqual(build.artifacts.files["server/manifest.json"]);
    const manifest = JSON.parse(new TextDecoder().decode(exported.folder.server!["manifest.json"]));
    expect(manifest.hashes.member).toBe(await checksum(build.artifacts.files["server/member.mjs"]));
  };
  const reader = "reader@managed.test";
  await setSignupPolicy(source.owner, project.id, { mode: "allowlist", allowlist: [reader] });
  await call(source, active, await account(source, active.hostname, "signup", reader));
  const moved = await move(build, active);
  await call(target, moved.receipt, moved.cookie);
}, 180_000);

test.skipIf(!wasm)("a Wasm initialization failure preserves the previous deployment", async () => {
  const valid = 'export function handle() { return new Response("original handler"); }';
  const project = projectFixture("managed_prepare", "old page", valid);
  await create(source, project);
  const first = await reviewed(source, project);
  const initial = await plan(first);
  const active = await apply(source, initial.planId);
  expect((await readReceipt(source, project.id, initial.planId)).receipt).toEqual(active);
  const reader = "reader@prepare.test";
  await setSignupPolicy(source.owner, project.id, { mode: "allowlist", allowlist: [reader] });
  const cookie = await account(source, active.hostname, "signup", reader);
  const before = await inspect(source, project.id);
  delete project.initialSettings;
  project.files["index.html"] = "<main>new page</main>";
  project.files["functions/member.js"] = 'throw new Error("fixture initialization failed");\n' + valid;
  const bad = await reviewed(source, project);
  await expect(plan(bad)).rejects.toThrow(/initialization|prepar/i);
  expect(await inspect(source, project.id)).toEqual(before);
  expect(await page(source, active)).toEqual(first.artifacts.files["dist/index.html"]);
  const handler = await appFetch(source, active.hostname, "/api/member", { headers: { cookie } });
  expect(handler.status).toBe(200);
  expect(await handler.text()).toBe("original handler");
}, 180_000);

test("a reviewed release binds its static assets to the confirmed plan", async () => {
  const project = projectFixture("managed_assets", "asset release");
  project.files["index.html"] += '<link rel="preload" href="/assets/data/series.json" as="fetch">';
  await create(source, project);
  const data = Buffer.from("[1,2]");
  const index = [{ path: "data/series.json", size: data.length, sha256: await checksum(data) }];
  const bundle = Buffer.concat([Buffer.from(JSON.stringify(index) + "\n"), data]);
  const build = await reviewed(source, { ...project, assetsDigest: await checksum(Buffer.from(JSON.stringify(index))) }, bundle);
  const review = await openReview(build);
  expect(await (await appFetch(source, review.hostname, "/assets/data/series.json")).text()).toBe("[1,2]");
  const upload = await source.owner.upload(Buffer.from("[]\n"), project.id, "assets");
  await expect(source.owner.call("release_plan", { ...build.args, assetsTransferId: upload.transferId })).rejects.toThrow("before review");
  await source.owner.cancel(upload.transferId);
  const planned = await source.owner.call<Plan>("release_plan", build.args);
  expect(planned).toMatchObject({ ...build.identity, assets: { files: 1, bytes: data.length, sha256: await checksum(bundle) } });
  const receipt = await apply(source, planned.planId);
  expect((await readReceipt(source, project.id, planned.planId)).receipt).toEqual(receipt);
  expect(await (await appFetch(source, receipt.hostname, "/assets/data/series.json")).text()).toBe("[1,2]");
  await expect(source.owner.call("transfer_status", { transferId: upload.transferId })).rejects.toThrow();
  const { initialSettings: _, ...next } = project;
  const inherited = await reviewed(source, next);
  const inheritedUrl = await openReview(inherited);
  expect(await (await appFetch(source, inheritedUrl.hostname, "/assets/data/series.json")).text()).toBe("[1,2]");
}, 120_000);
