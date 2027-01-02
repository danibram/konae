import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import recipeCases from "../kernel-rs/kernel/src/build-recipe-cases.json";
import { Database } from "bun:sqlite";
import { createHash } from "node:crypto";
import { existsSync } from "node:fs";
import { chmod, mkdir, mkdtemp, readFile, readdir, realpath, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { templateChoices } from "../src/lib/templates";
import { packageComponentFiles } from "../src/lib/portable-package";
import { PROJECT_TEMPLATES_FILE, renderProjectTemplates } from "./project-templates";
import { deploymentRecord, formatEvent, kernelEvents, mailEvents, serveEvents, type ReadRecord } from "./events";
import { localResetSummary, readReplyFile, readReplyInput, resolveScenarioPath, runScenario, ScenarioRefusal, testControls, testReply } from "./local-test";
import { usageRange } from "../src/lib/usage";
import { defaultModuleStates, generatedBuildScript } from "../src/lib/app-folder";
import { settingsDigest } from "./settings-digest";
import { sourceRevisionScope } from "./source-revision";
import { rehearsePulledSnapshot } from "./rehearse";
import type { Sources } from "../src/lib/what-happened";
import { DOMAIN_NEEDS_DEPLOYMENT, HELP, INIT_TEMPLATES, NO_INSTALLATION, SERVER_COMMANDS, TEST_ACCOUNT_EMAIL, VERIFY_BY_LINK, acquireLocalLifecycleLock, browserLogin, configOf, creatorVerificationToken, domainLocal, downloadKernel, hostnameLocal, ignoreInGit, initLocal, inviteTestAccount, invitationLink, isLoopbackUrl, kernelRecord, localKernel, loginCredentials, loginScopes, manifestSignupPolicy, pendingPull, pipedSecret, publishLocal, readSecret, resetData, serverCommandMessage, setSecret, signupPolicyWarning, toolArguments, buildLocal, type PromptInput } from "./konae";

const calls: Array<{ name: string; arguments: Record<string, unknown> }> = [];
const failing = new Set<string>();
const answers: Record<string, unknown> = {};
const uploads: string[] = [];
let beforeTool: ((name: string) => Promise<void>) | undefined;
const releaseUpload = () => JSON.parse(uploads.at(-1)!);
let server: ReturnType<typeof Bun.serve>;

async function mockPulled(root: string, packageId: string, snapshotId: string) {
  const bytes = new TextEncoder().encode("database component fixture");
  const pull = path.join(root, ".konae/pull");
  await mkdir(pull, { recursive: true });
  await writeFile(path.join(pull, packageComponentFiles.database), bytes);
  return {
    snapshotId,
    manifest: {
      format: "konae-package", version: 1, packageId, createdAt: 1, deploymentId: "app_test", projectId: "app_test",
      visibility: "public", publishedRevision: 1,
      contents: [{ name: "database", size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") }], excluded: [] } } as never;
}

beforeAll(() => {
  server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(request) {
      const message = await request.json() as { id?: string; method: string; params?: { name: string; arguments: Record<string, unknown> } };
      if (message.id === undefined) return new Response(null, { status: 202 });
      const reply = (result: unknown) => Response.json({ jsonrpc: "2.0", id: message.id, result });
      if (message.method === "initialize") return reply({ protocolVersion: "2025-11-25" });
      const { name, arguments: args } = message.params!;
      calls.push({ name, arguments: args });
      await beforeTool?.(name);
      if (name === "release_apply" && lostReleaseResponse) {
        lostReleaseResponse = false;
        return new Response(null, { status: 503 });
      }
      if (failing.has(name)) return reply({ isError: true, content: [{ type: "text", text: `${name} failed` }] });
      if (name === "transfer_begin") uploads.push("");
      if (name === "transfer_write") uploads[uploads.length - 1] += atob(String(args.data));
      const results: Record<string, unknown> = {
        project_create: { id: "app_test", name: "Test", slug: "test", manifest: {}, files: { "app.js": "" } },
        project_inspect: { deployment: null, sourcesRevision: 0 },
        transfer_begin: { transferId: `transfer_${uploads.length}`, size: 0, sha256: "", chunkBytes: 65_536 },
        release_plan: { planId: "plan_1", projectId: "app_test", expectedSourcesRevision: 0, expiresAt: Date.now() + 900_000, schema: { statements: [], losses: [], confirmation: null } },
        release_apply: { id: "dep_1", url: "http://test.localhost/" },
        projects_list: { projects: [{ project: { id: "app_test" } }] } };
      if (name === "release_read") {
        results.release_read = {
          planId: args.planId,
          projectId: args.projectId,
          receipt: failing.has("release_apply") ? null : answers.release_apply ?? results.release_apply, sourcesRevision: 1 };
      }
      return reply({ isError: false, structuredContent: { result: answers[name] ?? results[name] ?? {} } });
    } });
});

afterAll(() => server.stop(true));

let directory: string;
let lostReleaseResponse = false;
beforeEach(async () => {
  calls.length = 0;
  beforeTool = undefined;
  failing.clear();
  lostReleaseResponse = false;
  for (const name of Object.keys(answers)) delete answers[name];
  uploads.length = 0;
  directory = await mkdtemp(path.join(tmpdir(), "konae-cli-"));
  await mkdir(path.join(directory, "app"));
});
afterEach(async () => { await rm(directory, { recursive: true, force: true }); });

const origin = () => `http://127.0.0.1:${server.port}`;

function cli(...args: string[]) {
  return Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "konae.ts"), ...args], {
    env: {...process.env, KONAE_MCP_TOKEN: "token" }, stdout: "pipe", stderr: "pipe" });
}

const rootPackage = JSON.parse(await readFile(path.join(import.meta.dir, "../package.json"), "utf8")) as { version: string };

for (const { name, files, code, message } of recipeCases) {
  test("standard recipe conformance: " + name, async () => {
    for (const [file, contents] of Object.entries(files)) {
      const target = path.join(directory, "app", file);
      await mkdir(path.dirname(target), { recursive: true });
      await writeFile(target, contents);
    }
    await expect(buildLocal(directory, { recipe: "standard" })).rejects.toMatchObject(code ? { code, message } : { message });
    expect(await Bun.file(path.join(directory, "package.json")).exists()).toBe(false);
  });
}

test("a legacy root script requires its installation, while --standard only compiles the Capsule", async () => {
  await writeFile(path.join(directory, "app/app.js"), "document.title = 'konae-standard';");
  await writeFile(path.join(directory, "package.json"), JSON.stringify({ scripts: { build: "node legacy.js" } }));
  await expect(buildLocal(directory)).rejects.toThrow("Install the root package dependencies");
  await mkdir(path.join(directory, "dist"));
  await writeFile(path.join(directory, "dist/index.html"), "old build");
  const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };
  await expect(publishLocal(directory, config, "token", undefined, undefined, true)).rejects.toThrow("Install the root package dependencies");
  expect(calls).toEqual([]);
  await mkdir(path.join(directory, "node_modules"));
  const child = cli("build", "--standard", "--dir", directory);
  expect(await child.exited, await new Response(child.stderr).text()).toBe(0);
  expect(await readFile(path.join(directory, "dist/index.html"), "utf8")).toContain("konae-standard");
}, 330_000);

test("a declared build names npm ci when its root dependencies need installing", async () => {
  await mkdir(path.join(directory, "app/build"));
  await writeFile(path.join(directory, "app/build.json"), JSON.stringify({ version: 1, files: ["package.json", "package-lock.json"] }));
  await writeFile(path.join(directory, "app/build/package.json"), JSON.stringify({ devDependencies: { tool: "1.0.0" }, scripts: { build: "tool" } }));
  await writeFile(path.join(directory, "app/build/package-lock.json"), "{}");
  await expect(buildLocal(directory)).rejects.toThrow("Run `npm ci` in the app folder");
});

test("the version init writes is the one package.json and kernel-rs/Cargo.toml name", async () => {
  const cargo = await readFile(path.join(import.meta.dir, "../kernel-rs/Cargo.toml"), "utf8");
  const workspace = cargo.slice(cargo.indexOf("[workspace.package]"));
  expect(workspace.match(/^version = "(.*)"$/m)?.[1]).toBe(rootPackage.version);
});

test("a folder init wrote builds without npm install, with the built-in bundler", async () => {
  const folder = await mkdtemp(path.join(tmpdir(), "konae-fresh-"));
  try {
    const run = (...args: string[]) => Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "konae.ts"), ...args], {
      cwd: folder, env: Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith("KONAE_"))) as Record<string, string>, stdout: "pipe", stderr: "pipe",
    });
    const init = run("init", "--dir", folder, "--name", "Fresh");
    expect(await init.exited).toBe(0);
    expect(await stat(path.join(folder, "node_modules")).then(() => true, () => false)).toBe(false);
    const built = run("build", "--dir", folder);
    const [status, stderr] = await Promise.all([built.exited, new Response(built.stderr).text()]);
    expect(stderr).not.toContain("npm run build failed");
    expect(status).toBe(0);
    expect(await readFile(path.join(folder, "dist/index.html"), "utf8")).toContain("<");
  } finally {
    await rm(folder, { recursive: true, force: true });
  }
}, 60_000);

test("init keeps existing .gitignore entries and adds required entries once", async () => {
  const folder = await mkdtemp(path.join(tmpdir(), "konae-gitignore-"));
  try {
    await writeFile(path.join(folder, ".gitignore"), "private.txt\nnode_modules/\n");
    await initLocal(folder, { template: "tasks" });
    const modules = JSON.parse(await readFile(path.join(folder, "konae.json"), "utf8")).modules;
    expect(Object.keys(modules).sort()).toEqual(["files"]);
    expect(modules.files.on).toBe(true);
    const lines = (await readFile(path.join(folder, ".gitignore"), "utf8")).split(/\r?\n/);
    expect(lines.filter((line) => line === "private.txt")).toHaveLength(1);
    expect(lines.filter((line) => line === "node_modules/")).toHaveLength(1);
    expect(lines).toContain("data/");
    expect(lines).toContain(".konae/");
  } finally { await rm(folder, { recursive: true, force: true }); } });

test("downloadKernel verifies the release checksum and repairs a changed cached binary", async () => {
  const folder = await mkdtemp(path.join(tmpdir(), "konae-kernel-cache-"));
  const oldCache = process.env.KONAE_CACHE_DIR;
  const oldFetch = globalThis.fetch;
  const bytes = new Uint8Array([1, 2, 3, 4]);
  const digest = createHash("sha256").update(bytes).digest("hex");
  const os = process.platform === "darwin" ? "darwin" : "linux";
  const arch = process.arch === "arm64" ? "arm64" : "x64";
  const name = `kernel-test-${os}-${arch}`;
  const kernelDirectory = path.join(folder, "kernels", "test");
  const cachedBinary = path.join(kernelDirectory, name);
  await mkdir(kernelDirectory, { recursive: true });
  await writeFile(cachedBinary, new Uint8Array([9]));
  const priorInode = (await stat(cachedBinary)).ino;
  let downloads = 0;
  process.env.KONAE_CACHE_DIR = folder;
  globalThis.fetch = async (input) => {
    downloads++;
    return String(input).endsWith("SHA256SUMS")
      ? new Response(`${digest}  ${name}\n`)
      : new Response(bytes);
  };
  try {
    const binary = await downloadKernel("test");
    expect(await readFile(binary)).toEqual(bytes);
    expect((await stat(binary)).ino).not.toBe(priorInode);
    expect((await stat(binary)).mode & 0o777).toBe(0o755);
    expect((await readdir(kernelDirectory)).sort()).toEqual(["SHA256SUMS", name]);
    expect(downloads).toBe(2);
    await writeFile(binary, new Uint8Array([9]));
    expect(await downloadKernel("test")).toBe(binary);
    expect(await readFile(binary)).toEqual(bytes);
    expect(downloads).toBe(4);
  } finally {
    globalThis.fetch = oldFetch;
    if (oldCache === undefined) delete process.env.KONAE_CACHE_DIR; else process.env.KONAE_CACHE_DIR = oldCache;
    await rm(folder, { recursive: true, force: true });
  }
});

describe("konae CLI", () => {
  test("a folder build injects the SDK for each browser call shape and omits it for a static app", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "konae-folder-sdk-build-"));
    try {
      await initLocal(root, { template: "tasks" });
      await symlink(path.resolve("node_modules"), path.join(root, "node_modules"), "dir");
      const script = path.join(root, "app/app.js");
      const html = path.join(root, "app/index.html");
      for (const source of [
        'miniapp.actions.call("tasks.feed");',
        'const { actions } = window.miniapp; actions.call("tasks.feed");',
        'const api = window.miniapp; api.actions.call("tasks.feed");',
        'window.miniapp?.actions.call("tasks.feed");']) { await writeFile(script, source);
        const child = Bun.spawn(["node", "scripts/build.mjs"], { cwd: root, stdout: "pipe", stderr: "pipe" });
        const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
        expect(code, stdout + stderr).toBe(0);
        expect(await readFile(path.join(root, "dist/index.html"), "utf8")).toContain("data-konae-runtime");
      }
      await writeFile(script, "document.body.dataset.ready = 'yes';");
      await rm(path.join(root, "app/actions.json"), { force: true });
      await rm(path.join(root, "app/schema.sql"), { force: true });
      await writeFile(html, '<!doctype html><html><head><title>Static</title></head><body>Home<script type="module" src="app.js"></script></body></html>');
      const child = Bun.spawn(["node", "scripts/build.mjs"], { cwd: root, stdout: "pipe", stderr: "pipe" });
      const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited]);
      expect(code, stdout + stderr).toBe(0);
      expect(await readFile(path.join(root, "dist/index.html"), "utf8")).not.toContain("data-konae-runtime");
    } finally { await rm(root, { recursive: true, force: true }); }
  });

  test("a page build refreshes generated runtime and builder files in an older app folder", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "konae-old-page-builder-"));
    try {
      await mkdir(path.join(root, "app"), { recursive: true });
      await mkdir(path.join(root, "scripts"), { recursive: true });
      await symlink(path.resolve("node_modules"), path.join(root, "node_modules"), "dir");
      await writeFile(path.join(root, "package.json"), JSON.stringify({ scripts: { build: "node scripts/build.mjs" } }));
      await writeFile(path.join(root, "konae.json"), JSON.stringify({ manifest: { version: 1 } }));
      await writeFile(path.join(root, "app/index.html"), "<!doctype html><html><body>Home<script type=\"module\" src=\"app.js\"></script></body></html>");
      await writeFile(path.join(root, "app/app.js"), "miniapp.page.url('/posts');");
      await writeFile(path.join(root, "app/actions.json"), JSON.stringify({ version: 1, actions: { "posts.head": { kind: "query", access: "anonymous", statement: "SELECT title FROM posts LIMIT 1", bindings: [], page: { path: "/posts", file: "post.html" } } } }));
      await writeFile(path.join(root, "scripts/static-artifact.mjs"), "old builder");
      await writeFile(path.join(root, "scripts/runtime.js"), "old runtime");
      await writeFile(path.join(root, "scripts/build.mjs"), generatedBuildScript());
      await writeFile(path.join(root, "scripts/local-builder.mjs"), "export async function bundleModule() { return { script: 'window.miniapp.page.url(\"/posts\");', styles: '' }; }");
      await buildLocal(root);
      expect(await readFile(path.join(root, "scripts/static-artifact.mjs"), "utf8")).toContain("rewritePageUrls");
      expect(await readFile(path.join(root, "scripts/runtime.js"), "utf8")).toContain("page: {");
      expect(await readFile(path.join(root, "scripts/babel-parser.cjs"), "utf8")).toContain("parseExpression");
      expect(await readFile(path.join(root, "scripts/BABEL-PARSER-LICENSE"), "utf8")).toContain("Permission is hereby granted");
    } finally { await rm(root, { recursive: true, force: true }); }
  });

  test("a static app build refreshes its builder and omits the SDK", async () => {
    const root = await mkdtemp(path.join(tmpdir(), "konae-old-static-builder-"));
    try {
      await mkdir(path.join(root, "app"), { recursive: true });
      await mkdir(path.join(root, "scripts"), { recursive: true });
      await symlink(path.resolve("node_modules"), path.join(root, "node_modules"), "dir");
      await writeFile(path.join(root, "package.json"), JSON.stringify({ scripts: { build: "node scripts/build.mjs" } }));
      await writeFile(path.join(root, "konae.json"), JSON.stringify({ visibility: "public", modules: { seo: { on: true } }, manifest: { version: 1 } }));
      await writeFile(path.join(root, "app/index.html"), '<!doctype html><html><head><title>Static</title></head><body>Home<script type="module" src="app.js"></script></body></html>');
      await writeFile(path.join(root, "app/app.js"), "document.body.dataset.ready = 'yes';");
      await writeFile(path.join(root, "scripts/static-artifact.mjs"), "old builder");
      await writeFile(path.join(root, "scripts/build.mjs"), generatedBuildScript());
      await writeFile(path.join(root, "scripts/local-builder.mjs"), "export async function bundleModule() { return { script: \"document.body.dataset.ready = 'yes';\", styles: '' }; }");
      await writeFile(path.join(root, "scripts/runtime.js"), "old runtime");
      await buildLocal(root);
      expect(await readFile(path.join(root, "scripts/static-artifact.mjs"), "utf8")).toContain("assembleStaticArtifact");
      expect(await readFile(path.join(root, "scripts/build.mjs"), "utf8")).toContain("browserCall");
      expect(await readFile(path.join(root, "dist/index.html"), "utf8")).not.toContain("runtime.js");
      expect(await stat(path.join(root, "dist/runtime.js")).then(() => true, () => false)).toBe(false);
    } finally { await rm(root, { recursive: true, force: true }); }
  });

  test("publish --plan calls release_plan only, leaves success markers alone, and releases uploads", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    await writeFile(path.join(directory, ".konae-source-marker"), "untouched");
    await mkdir(path.join(directory, ".konae"));
    await writeFile(path.join(directory, ".konae/source-revision.json"), "marker-before");
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };

    const plan = await publishLocal(directory, config, "token", undefined, undefined, true);

    expect(calls.map((call) => call.name)).toContain("release_plan");
    expect(calls.map((call) => call.name)).not.toContain("release_apply");
    expect(calls.map((call) => call.name)).not.toContain("project_create");
    expect(calls.filter((call) => call.name === "transfer_cancel")).toHaveLength(2);
    expect(await readFile(path.join(directory, ".konae/source-revision.json"), "utf8")).toBe("marker-before");
    expect(await stat(path.join(directory, ".konae/published.json")).then(() => true, () => false)).toBe(false);
    expect(plan.artifactDigest).toMatch(/^[a-f0-9]{64}$/);
    expect(Date.parse(plan.expiresAt)).toBeGreaterThan(Date.now());
  });

  test("publish uses the prepared dist without running an exported custom build script", async () => {
    await writeFile(path.join(directory, "konae.json"), JSON.stringify({ id: "app_test", name: "Test", slug: "test", visibility: "private", manifest: { version: 1 } }));
    const buildFiles = ["package.json", "package-lock.json", "scripts/build.mjs"];
    await writeFile(path.join(directory, "app/build.json"), JSON.stringify({ version: 1, files: buildFiles }));
    await mkdir(path.join(directory, "app/build/scripts"), { recursive: true });
    await writeFile(path.join(directory, "app/build/package.json"), JSON.stringify({ scripts: { build: "node scripts/build.mjs" } }));
    await writeFile(path.join(directory, "app/build/package-lock.json"), "{}");
    await writeFile(path.join(directory, "app/build/scripts/build.mjs"), "await Bun.write('custom-build-ran', 'yes');");
    await mkdir(path.join(directory, "dist"));
    await writeFile(path.join(directory, "dist/index.html"), "prepared release");
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };

    await publishLocal(directory, config, "token", undefined, undefined, true);

    expect(await readFile(path.join(directory, "dist/index.html"), "utf8")).toBe("prepared release");
    expect(await stat(path.join(directory, "custom-build-ran")).then(() => true, () => false)).toBe(false);
    expect(calls.map((call) => call.name)).toContain("release_plan");
  });

  test("publish --plan reports transfer cleanup failure and still returns the plan", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    failing.add("transfer_cancel");
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };
    const warnings: string[] = [];

    const plan = await publishLocal(directory, config, "token", (message) => warnings.push(message), undefined, true);

    expect(plan.plan.planId).toBe("plan_1");
    expect(warnings).toHaveLength(2);
  });

  test("publish --plan uses a local-only first-release plan without creating a remote project", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    answers.projects_list = { projects: [] };
    const config = { url: origin(), project: { id: "app_new", name: "New", slug: "new", manifest: {} } };

    const plan = await publishLocal(directory, config, "token", undefined, undefined, true);

    expect(plan.plan.mode).toBe("local-first-release");
    expect(calls.map((call) => call.name)).toEqual(["projects_list"]);
    expect(plan.expiresAt).toBeNull();
  });

  test("a failed clean-baseline rehearsal uses pull's snapshot, not edited local data", async () => {
    const folder = await mkdtemp(path.join(tmpdir(), "konae-rehearsal-test-"));
    const pull = path.join(folder, ".konae/pull");
    const localData = path.join(folder, "data/database.sqlite");
    try {
      await mkdir(path.join(folder, "app"), { recursive: true });
      await mkdir(path.join(folder, "dist"), { recursive: true });
      await mkdir(pull, { recursive: true });
      await mkdir(path.join(folder, "files-archive"), { recursive: true });
      await mkdir(path.dirname(localData), { recursive: true });
      await writeFile(path.join(folder, "konae.json"), JSON.stringify({ id: "app_test", name: "Candidate", slug: "candidate", manifest: {} }));
      await writeFile(path.join(folder, "app/actions.json"), "{\"actions\":{}}");
      await writeFile(path.join(folder, "app/schema.sql"), "CREATE TABLE tasks (id INTEGER PRIMARY KEY);");
      await writeFile(path.join(folder, "dist/index.html"), "candidate build");
      const remoteBytes = new Uint8Array([1, 2, 3]);
      const identityBytes = new Uint8Array([4, 5, 6]);
      const localBytes = new Uint8Array([9, 8, 7]);
      const archiveIndex = Buffer.from('{"files":[]}');
      await writeFile(path.join(pull, packageComponentFiles.database), remoteBytes);
      await writeFile(path.join(pull, packageComponentFiles.identity), identityBytes);
      await writeFile(path.join(folder, "files-archive/index.json"), archiveIndex);
      await writeFile(path.join(folder, "files-archive/blob-1"), new Uint8Array([7]));
      const filesTarPath = path.join(pull, packageComponentFiles.files);
      const filesTar = Bun.spawn(["tar", "-cf", filesTarPath, "-C", path.join(folder, "files-archive"), "index.json", "blob-1"], { stdout: "pipe", stderr: "pipe" });
      expect(await filesTar.exited).toBe(0);
      const filesBytes = new Uint8Array(await readFile(filesTarPath));
      await writeFile(localData, localBytes);
      const component = (name: string, bytes: Uint8Array) => ({ name, size: bytes.length, sha256: createHash("sha256").update(bytes).digest("hex") });
      const manifest = { format: "konae-package", version: 1, packageId: "pkg_baseline", createdAt: 1, deploymentId: "dep_test", projectId: "app_test", visibility: "private", publishedRevision: 1, contents: [component("database", remoteBytes), component("identity", identityBytes), component("files", filesBytes)], excluded: [] };
      await writeFile(path.join(pull, "pull.json"), JSON.stringify({ manifest, from: "http://localhost", at: 1, sourceBaseline: { packageId: "pkg_old", sourceDigest: "old-source-digest", sourcesRevision: 8, capturedAt: 1 } }));

      await expect(rehearsePulledSnapshot(folder, { id: "app_test", name: "Candidate", slug: "candidate", visibility: "private", signupPolicy: { mode: "invitation" }, signInMethods: ["password"], kernel: "test", manifest: {} }, async (scratch, snapshot) => {
        expect(scratch).not.toBe(folder);
        expect(await readFile(path.join(scratch, "app/schema.sql"), "utf8")).toContain("tasks");
        expect(await readFile(path.join(scratch, "dist/index.html"), "utf8")).toBe("candidate build");
        expect(JSON.parse(await readFile(path.join(scratch, "konae.json"), "utf8")).name).toBe("Candidate");
        expect(await readFile(path.join(snapshot, "data/database.sqlite"))).toEqual(remoteBytes);
        expect(await readFile(path.join(snapshot, "data/identity.sqlite"))).toEqual(identityBytes);
        expect(await readFile(path.join(snapshot, "data/files/index.json"))).toEqual(archiveIndex);
        expect(await readFile(path.join(scratch, "app/schema.sql"), "utf8")).not.toContain("old published schema");
        throw Error("schema validation failed");
      })).rejects.toThrow("schema validation failed");
      expect(await readFile(localData)).toEqual(localBytes);
    } finally { await rm(folder, { recursive: true, force: true }); } });

  test.each(["release_plan", "release_apply"])("a failed %s releases its upload so later publishes can proceed", async (step) => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    failing.add(step);
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };

    for (let attempt = 0; attempt < 9; attempt++) {
      await expect(publishLocal(directory, config, "token")).rejects.toThrow(`${step} failed`);
    }
    expect(calls.filter((call) => call.name === "transfer_cancel")).toHaveLength(18);
    failing.clear();
    expect((await publishLocal(directory, config, "token")).url).toBe("http://test.localhost/");
  });

  test("a lost publish response is recovered by plan ID without replaying apply", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    lostReleaseResponse = true;
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };

    const result = await publishLocal(directory, config, "token");

    expect(result.url).toBe("http://test.localhost/");
    expect(calls.filter(({ name }) => name === "release_apply")).toHaveLength(1);
    expect(calls.filter(({ name }) => name === "release_read").map((call) => call.arguments))
      .toEqual([{ projectId: "app_test", planId: "plan_1" }]);
    expect(JSON.parse(await readFile(path.join(directory, ".konae", "release-plan.json"), "utf8")).planId).toBe("plan_1");
  });

  test("cleanup failure preserves the publishing error", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    failing.add("release_plan");
    failing.add("transfer_cancel");
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };

    await expect(publishLocal(directory, config, "token")).rejects.toThrow("release_plan failed");
  });

  test("a publish whose upload cannot be released afterwards still reports the release", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    await writeFile(path.join(directory, "app", "index.html"), "<main id=app></main>");
    failing.add("transfer_cancel");
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };

    const receipt = await publishLocal(directory, config, "token");

    expect(receipt.url).toBe("http://test.localhost/");
    expect(calls.map((call) => call.name)).toContain("transfer_cancel");
    expect(releaseUpload().visibility).toBe("private");
    const html = await readFile(path.join(directory, "dist/index.html"), "utf8");
    expect(html).not.toContain("data-konae-runtime");
  });

  test("publish records the settings it used when the folder changes while confirming schema", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    const settings = { id: "app_test", name: "Original", slug: "test", visibility: "private", kernel: "0.14.4", manifest: {} } as const;
    const edited = { ...settings, name: "Edited during confirmation" };
    const settingsFile = path.join(directory, "konae.json");
    await writeFile(settingsFile, JSON.stringify(settings));
    answers.release_plan = {
      planId: "plan_1", expectedSourcesRevision: 0, expiresAt: Date.now() + 900_000,
      schema: { statements: [], losses: [], confirmation: "confirm-fixture" } };
    const receipt = await publishLocal(directory, configOf(settings, origin()), "token", undefined, async () => {
      await writeFile(settingsFile, JSON.stringify(edited));
      return true;
    });
    expect(receipt.url).toBe("http://test.localhost/");
    expect(releaseUpload().project.name).toBe(settings.name);
    expect(JSON.parse(await readFile(settingsFile, "utf8"))).toEqual(edited);
    const marker = JSON.parse(await readFile(path.join(directory, ".konae/source-revision.json"), "utf8"));
    expect(marker).toMatchObject({ sourcesRevision: 1, settingsDigest: settingsDigest(settings), treeDigest: expect.stringMatching(/^[a-f0-9]{64}$/) });
  });

  test("publish keeps the base revision captured before the source tree when pull advances the marker", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('old tree');");
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };
    const markerFile = path.join(directory, ".konae/source-revision.json");
    const mark = (sourcesRevision: number) => writeFile(markerFile, JSON.stringify({
...sourceRevisionScope(config.url, config.project.id), sourcesRevision }));
    await mkdir(path.dirname(markerFile));
    await mark(3);
    answers.project_inspect = { deployment: { id: "app_test" }, sourcesRevision: 4 };
    failing.add("release_plan");
    beforeTool = async (name) => {
      if (name === "project_inspect") {
        await writeFile(path.join(directory, "app", "app.js"), "console.log('new tree');");
        await mark(4);
      }
    };

    await expect(publishLocal(directory, config, "token")).rejects.toThrow("release_plan failed");
    expect(JSON.parse(uploads[0]).files["app.js"]).toBe("console.log('old tree');");
    expect(calls.find(({ name }) => name === "release_plan")?.arguments.observedSourcesRevision).toBe(3);
    expect(calls.some(({ name }) => name === "release_apply")).toBe(false);
  });

  test("local record failure preserves the confirmed publish receipt", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    await mkdir(path.join(directory, ".konae/source-revision.json"), { recursive: true });
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };
    const warnings: string[] = [];

    await expect(publishLocal(directory, config, "token", (message) => warnings.push(message))).resolves.toMatchObject({ url: "http://test.localhost/" });
    expect(calls.filter(({ name }) => name === "release_apply")).toHaveLength(1);
    expect(warnings).toEqual([expect.stringContaining("Konae returned a release receipt for http://test.localhost/")]);
  });

  test("a publish sends the files of app/ in an upload of their own and names both uploads to release_plan", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    await writeFile(path.join(directory, "app", "index.html"), "<main id=app></main>");
    await mkdir(path.join(directory, "app", "public"));
    await mkdir(path.join(directory, "app", "notes", "empty"), { recursive: true });
    await writeFile(path.join(directory, "app", "public", "logo.png"), new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0, 0xff]));
    await writeFile(path.join(directory, "app", "public", ".DS_Store"), new Uint8Array([0, 0, 0, 1, 0xff]));
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };

    await publishLocal(directory, config, "token");

    expect(uploads).toHaveLength(2);
    const sources = JSON.parse(uploads[0]);
    expect(Object.keys(sources.files).sort()).toEqual(["app.js", "index.html", "public/logo.png"]);
    expect(sources.encodings).toEqual({ "public/logo.png": "base64" });
    expect(sources.directories.sort()).toEqual(["notes", "notes/empty", "public"]);
    expect(releaseUpload().project).toEqual({ id: "app_test", name: "Test", slug: "test", manifest: {} });
    expect(calls.find((call) => call.name === "release_plan")!.arguments).toEqual({ transferId: "transfer_2", sourcesTransferId: "transfer_1", observedSourcesRevision: 0 });
    expect(calls.filter((call) => call.name === "transfer_cancel").map((call) => call.arguments.transferId)).toEqual(["transfer_1", "transfer_2"]);
  });

  test("a publish past the sources limit is refused before a byte travels, naming the total, the limit and the largest files", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    await writeFile(path.join(directory, "app", "index.html"), "<main id=app></main>");
    await mkdir(path.join(directory, "app", "raw"));
    await writeFile(path.join(directory, "app", "raw", "big.bin"), new Uint8Array(20 * 1024 * 1024));
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };

    await expect(publishLocal(directory, config, "token")).rejects.toThrow("app/ holds 20.1 MiB. A project's sources hold at most 20 MiB. The largest files are raw/big.bin (20.0 MiB), index.html (20 bytes) and app.js (18 bytes).");
    expect(calls.map((call) => call.name)).not.toContain("transfer_begin");
    expect(calls.map((call) => call.name)).not.toContain("project_create");
  });

  test("login adds manage_users and export_data only when a flag asks", () => {
    expect(loginScopes([])).toEqual(["read", "write", "publish"]);
    expect(loginScopes(["--manage-users"])).toEqual(["read", "write", "publish", "manage_users"]);
    expect(loginScopes(["--export-data", "--manage-users"])).toEqual(["read", "write", "publish", "manage_users", "export_data"]);
  });

  test("login --browser checks state, exchanges the code with its PKCE verifier, and gives up after the timeout", async () => {
    let challenge = ""; let exchanged: URLSearchParams | undefined;
    const issuer = Bun.serve({
      port: 0, async fetch(request) { const url = new URL(request.url); const origin = url.origin;
        if (url.pathname === "/.well-known/oauth-protected-resource") return Response.json({ resource: `${origin}/mcp`, authorization_servers: [origin] });
        if (url.pathname === "/.well-known/oauth-authorization-server") return Response.json({ issuer: origin, authorization_endpoint: `${origin}/oauth/authorize`, token_endpoint: `${origin}/oauth/token`, registration_endpoint: `${origin}/oauth/register` });
        if (url.pathname === "/oauth/register") return Response.json({ client_id: "cli", ...(await request.json() as object) }, { status: 201 });
        if (url.pathname === "/oauth/token") { exchanged = new URLSearchParams(await request.text()); return Response.json({ access_token: "lb_token", expires_in: 86400 }); }
        return new Response("", { status: 404 });
      } });
    const origin = `http://127.0.0.1:${issuer.port}`;
    const lines: string[] = [];
    try {
      const signedIn = await browserLogin(origin, ["read", "write", "publish", "export_data"], {
        print: (line) => lines.push(line), openUrl: (address) => void (async () => { const authorize = new URL(address);
          challenge = authorize.searchParams.get("code_challenge")!;
          const callback = new URL(authorize.searchParams.get("redirect_uri")!);
          callback.searchParams.set("code", "the-code"); callback.searchParams.set("state", "forged");
          expect((await fetch(callback)).status).toBe(400);
          callback.searchParams.set("state", authorize.searchParams.get("state")!); callback.searchParams.set("iss", origin);
          expect((await fetch(callback)).status).toBe(200);
        })() });
      expect(signedIn).toEqual({ token: "lb_token", expiresIn: 86400 });
      expect(exchanged?.get("code")).toBe("the-code");
      expect(exchanged?.get("resource")).toBe(`${origin}/mcp`);
      const digest = new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(exchanged!.get("code_verifier")!)));
      expect(Buffer.from(digest).toString("base64url")).toBe(challenge);
      expect(lines.join("\n")).toContain(`${origin}/oauth/authorize?`);
      expect(lines.join("\n")).toContain("scope=read+write+publish+export_data");
      expect(lines.join("\n")).not.toContain("the-code");

      await expect(browserLogin(origin, ["read"], { print: () => {}, open: false, timeoutMs: 50 })).rejects.toThrow("Nobody finished the sign-in within");
    } finally { issuer.stop(true); }
    expect(HELP).toContain("--browser");
    expect(NO_INSTALLATION).toContain("--url");
    expect(NO_INSTALLATION).toContain("login --browser");
  });

  test("secret set takes the value from stdin without its last line break and reads the name back", async () => {
    expect(pipedSecret("abc\n")).toBe("abc");
    expect(pipedSecret("abc\r\n")).toBe("abc");
    expect(pipedSecret("abc\n\n")).toBe("abc\n");
    const made: Array<[string, unknown]> = [];
    const listed = { secrets: [{ name: "google_client_secret", use: "google", updatedAt: 0 }] };
    const client = { call: async (name: string, input: unknown) => { made.push([name, input]); return (name === "secrets_list" ? listed : {}) as never; } };
    const line = await setSecret(client, "p1", "google_client_secret", "a-value-of-16-chars", "google");
    expect(made).toEqual([
      ["secret_set", { projectId: "p1", name: "google_client_secret", value: "a-value-of-16-chars", use: "google" }],
      ["secrets_list", { projectId: "p1" }]]);
    expect(line).toContain("google_client_secret on p1 for use google");
    expect(line).not.toContain("a-value-of-16-chars");
    await expect(setSecret(client, "p1", "other", "a-value-of-16-chars")).rejects.toThrow("secrets_list does not list other");
    expect(made[2]).toEqual(["secret_set", { projectId: "p1", name: "other", value: "a-value-of-16-chars" }]);
  });

  test("login --verify-from reads the newest creator verification link for the email and works only on this machine", async () => {
    const line = (to: string, scope: string, purpose: string, token: string) => JSON.stringify({ to, purpose, scope, link: `http://127.0.0.1:4173/_konae/owner/login#${purpose}=${token}`, expiresAt: 1 });
    const mailbox = [
      line("ada@example.test", "creator", "verification", "old"),
      line("ada@example.test", "deployment:app", "verification", "app-account"),
      line("bob@example.test", "creator", "verification", "bob"),
      line("ada@example.test", "creator", "recovery", "recovery"),
      "not json", line("Ada@Example.test", "creator", "verification", "new")].join("\n");
    expect(creatorVerificationToken(mailbox, "ada@example.test")).toBe("new");
    expect(creatorVerificationToken(mailbox, "ada@example.test", 6)).toBeUndefined();
    expect(creatorVerificationToken(mailbox, "cara@example.test")).toBeUndefined();
    for (const url of ["http://localhost:4173", "http://127.0.0.1:19400", "http://[::1]:8787", "http://kernel.localhost"]) expect(isLoopbackUrl(url)).toBe(true);
    for (const url of ["https://konae.example.com", "http://192.168.1.4:4173", "http://localhost.example.com"]) expect(isLoopbackUrl(url)).toBe(false);
    expect(HELP).toContain("--verify-from <mailbox.jsonl>");
    expect(VERIFY_BY_LINK).toContain("--verify-from");
    const run = Bun.spawn([process.execPath, "run", "scripts/konae.ts", "login", "--dir", tmpdir(), "--url", "https://konae.example.com", "--verify-from", "/tmp/mailbox.jsonl"], {
      env: {...process.env, KONAE_EMAIL: "ada@example.test", KONAE_PASSWORD: "a-long-password" }, stderr: "pipe", stdout: "ignore" });
    expect(await run.exited).toBe(1);
    expect(await new Response(run.stderr).text()).toContain("--verify-from reads a development mailbox on this machine, so it works only with a Kernel on localhost or 127.0.0.1, not konae.example.com.");
  });

  test("login without KONAE_PASSWORD or KONAE_EMAIL and without a terminal refuses as before", async () => {
    const refusal = "Set KONAE_EMAIL and KONAE_PASSWORD, or run login --browser to sign in through the browser without them. To create the account, also set KONAE_INVITATION_CODE, or KONAE_SETUP_KEY for the first owner.";
    await expect(loginCredentials({ KONAE_EMAIL: "ada@example.test" }, { isTTY: false })).rejects.toThrow(refusal);
    await expect(loginCredentials({ KONAE_PASSWORD: "a-long-password" }, { isTTY: undefined })).rejects.toThrow(refusal);
    const environment = Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith("KONAE_"))) as Record<string, string>;
    const run = Bun.spawn([process.execPath, "run", "scripts/konae.ts", "login", "--dir", tmpdir(), "--url", origin()], {
      env: {...environment, KONAE_EMAIL: "ada@example.test" }, stdin: "ignore", stderr: "pipe", stdout: "ignore" });
    expect(await run.exited).toBe(1);
    expect(await new Response(run.stderr).text()).toContain(refusal);
  });

  test("login asks on a terminal only for what the environment leaves unset", async () => {
    const asked: Array<[string, boolean]> = [];
    const answer = async (question: string, secret: boolean) => { asked.push([question, secret]); return secret ? "a-long-password" : " ada@example.test "; };
    expect(await loginCredentials({}, { isTTY: true }, answer)).toEqual({ email: "ada@example.test", password: "a-long-password" });
    expect(asked).toEqual([["Email: ", false], ["Password for ada@example.test: ", true]]);
    asked.length = 0;
    expect(await loginCredentials({ KONAE_EMAIL: "bob@example.test" }, { isTTY: true }, answer)).toEqual({ email: "bob@example.test", password: "a-long-password" });
    expect(asked).toEqual([["Password for bob@example.test: ", true]]);
    asked.length = 0;
    expect(await loginCredentials({ KONAE_EMAIL: "bob@example.test", KONAE_PASSWORD: "set-in-env" }, { isTTY: true }, answer)).toEqual({ email: "bob@example.test", password: "set-in-env" });
    expect(asked).toEqual([]);
  });

  test("the password prompt does not echo, edits with backspace, restores the terminal and rejects on Ctrl-C", async () => {
    const stream = () => {
      let listener: ((chunk: string) => void) | undefined;
      const state = { raw: [] as boolean[], paused: 0, output: "" };
      const input: PromptInput = {
        setRawMode: (on) => { state.raw.push(on); }, resume: () => {}, pause: () => { state.paused++; },
        on: (_, next) => { listener = next; }, off: () => { listener = undefined; } };
      return { state, input, type: (text: string) => listener?.(text), listening: () => listener !== undefined, output: { write: (text: string) => { state.output += text; } } };
    };
    const typed = stream();
    const secret = readSecret("Password for ada@example.test: ", typed.input, typed.output);
    typed.type("a-lon");
    typed.type("x\u007fg-password\r");
    expect(await secret).toBe("a-long-password");
    expect(typed.state.output).toBe("Password for ada@example.test: \n");
    expect(typed.state.raw).toEqual([true, false]);
    expect(typed.state.paused).toBe(1);
    expect(typed.listening()).toBe(false);

    const cancelled = stream();
    const refused = readSecret("Password: ", cancelled.input, cancelled.output);
    cancelled.type("abc\u0003");
    await expect(refused).rejects.toThrow("Cancelled.");
    expect(cancelled.state.raw).toEqual([true, false]);
    expect(cancelled.listening()).toBe(false);
  });

  test("help says login asks for what is unset, and that dev invites the test account and keeps the Kernel's file limit", () => {
    const flat = HELP.replace(/\s+/g, " ");
    expect(flat).toContain("asks for either one that is unset when there is a terminal");
    expect(flat).toContain(`invited at ${TEST_ACCOUNT_EMAIL}`);
    expect(flat).toContain("KONAE_FILE_MAX_BYTES raises that limit");
  });

  test("the invitation link is the newest line for the address, past the lines already seen", () => {
    const line = (to: string, scope: string, purpose: string, token: string) => JSON.stringify({ to, purpose, scope, link: `http://localhost:8796/_konae/account#${purpose}=${token}`, expiresAt: 1 });
    const mailbox = [
      line("test@example.com", "deployment:app", "invitation", "old"),
      line("other@example.com", "deployment:app", "invitation", "other"),
      line("test@example.com", "creator", "invitation", "owner"),
      line("test@example.com", "deployment:app", "recovery", "recovery"),
      "not json", line("Test@Example.com", "deployment:app", "invitation", "new")].join("\n");
    expect(invitationLink(mailbox, "test@example.com")).toBe("http://localhost:8796/_konae/account#invitation=new");
    expect(invitationLink(mailbox, "test@example.com", 6)).toBeUndefined();
    expect(invitationLink(mailbox, "cara@example.com")).toBeUndefined();
  });

  test("dev invites the test account once, waits for its link, and says nothing new when accounts exist", async () => {
    const mailbox = path.join(directory, "mailbox.jsonl");
    const link = "http://localhost:8796/_konae/account#invitation=abc";
    const stub = (users: unknown[], afterInvite?: () => Promise<void>) => {
      const ran: string[][] = [];
      return { ran, kernel: { async run(args: string[]) {
        ran.push(args);
        if (args[0] === "users") return JSON.stringify({ users, nextCursor: null });
        await afterInvite?.();
        return "{}";
      } } };
    };
    const empty = stub([], async () => { await writeFile(mailbox, `${JSON.stringify({ to: TEST_ACCOUNT_EMAIL, purpose: "invitation", scope: "deployment:app", link, expiresAt: 1 })}\n`); });
    expect(await inviteTestAccount(empty.kernel, mailbox, 2)).toEqual({ line: `Test account: open ${link} and choose a password.` });
    expect(empty.ran).toEqual([["users"], ["invite", TEST_ACCOUNT_EMAIL]]);

    const held = stub([{ userId: "u1", email: "ada@example.test", state: "pending" }]);
    expect(await inviteTestAccount(held.kernel, mailbox, 2)).toEqual({});
    expect(held.ran).toEqual([["users"]]);

    const silent = stub([]);
    const lost = await inviteTestAccount(silent.kernel, path.join(directory, "none.jsonl"), 0.3);
    expect(lost.line).toBeUndefined();
    expect(lost.failed).toContain("did not reach");
    const refused = await inviteTestAccount({ async run(args) { if (args[0] === "users") return JSON.stringify({ users: [] }); throw Error("This app is closed."); } }, mailbox, 1);
    expect(refused).toEqual({ failed: "This app is closed." });
  });

  test("a local Kernel keeps the Kernel's own per-file limit, a 1 TiB quota, and takes either from the environment", async () => {
    const saved = { quota: process.env.KONAE_FILES_QUOTA_BYTES, file: process.env.KONAE_FILE_MAX_BYTES, bin: process.env.KONAE_KERNEL_BIN };
    const fake = path.join(directory, "kernel");
    await writeFile(fake, `#!${process.execPath}\nconsole.log(JSON.stringify({executionTest: 1}));\n`);
    await chmod(fake, 0o700);
    try {
      process.env.KONAE_KERNEL_BIN = fake;
      delete process.env.KONAE_FILES_QUOTA_BYTES; delete process.env.KONAE_FILE_MAX_BYTES;
      const settings = await initLocal(path.join(directory, "app-folder"), { name: "Probe" });
      const bare = await localKernel(path.join(directory, "app-folder"), settings);
      expect(bare.env.KONAE_EXECUTION_MODE).toBe("test");
      expect(bare.env.KONAE_FILES_QUOTA_BYTES).toBe(String(1024 ** 4));
      expect("KONAE_FILE_MAX_BYTES" in bare.env).toBe(false);
      process.env.KONAE_FILE_MAX_BYTES = "5242880"; process.env.KONAE_FILES_QUOTA_BYTES = "10485760";
      const raised = await localKernel(path.join(directory, "app-folder"), settings);
      expect([raised.env.KONAE_FILE_MAX_BYTES, raised.env.KONAE_FILES_QUOTA_BYTES]).toEqual(["5242880", "10485760"]);
    } finally {
      for (const [name, value] of [["KONAE_FILES_QUOTA_BYTES", saved.quota], ["KONAE_FILE_MAX_BYTES", saved.file], ["KONAE_KERNEL_BIN", saved.bin]] as const) {
        if (value === undefined) delete process.env[name]; else process.env[name] = value;
      }
    }
  });

  test("a local Kernel passes the explicit functions runner policy and drops other Konae settings", async () => {
    const names = ["KONAE_FUNCTIONS_RUNNER", "KONAE_FUNCTIONS_RUNNER_KIND", "KONAE_FUNCTIONS_DEVELOPMENT", "KONAE_FUNCTIONS_CGROUP", "KONAE_FUNCTIONS_UID", "KONAE_FUNCTIONS_GID", "KONAE_FUNCTIONS_PREPARER", "KONAE_FUNCTIONS_WASM_CACHE", "KONAE_FUNCTIONS_WASM_CACHE_BYTES", "KONAE_OTLP_TRACES_ENDPOINT", "KONAE_OTLP_TRACES_HEADERS", "KONAE_OTLP_TRACES_SAMPLE_RATE", "KONAE_STARLING_CACHE", "KONAE_STARLING_BUILDER", "KONAE_SETUP_KEY", "KONAE_KERNEL_BIN"] as const;
    const saved = Object.fromEntries(names.map((name) => [name, process.env[name]]));
    const fake = path.join(directory, "kernel");
    await writeFile(fake, `#!${process.execPath}\nconsole.log(JSON.stringify({executionTest: 1}));\n`);
    await chmod(fake, 0o700);
    try {
      process.env.KONAE_KERNEL_BIN = fake;
      process.env.KONAE_FUNCTIONS_RUNNER = "/tmp/functions-runner";
      process.env.KONAE_FUNCTIONS_RUNNER_KIND = "wasm";
      process.env.KONAE_FUNCTIONS_DEVELOPMENT = "1";
      process.env.KONAE_FUNCTIONS_CGROUP = "/tmp/functions-cgroup";
      process.env.KONAE_FUNCTIONS_UID = "20002";
      process.env.KONAE_FUNCTIONS_GID = "20002";
      process.env.KONAE_FUNCTIONS_PREPARER = "/tmp/functions-prepare";
      process.env.KONAE_FUNCTIONS_WASM_CACHE = "/tmp/functions-cache";
      process.env.KONAE_FUNCTIONS_WASM_CACHE_BYTES = "4294967296";
      process.env.KONAE_OTLP_TRACES_ENDPOINT = "http://127.0.0.1:4318/v1/traces";
      process.env.KONAE_OTLP_TRACES_HEADERS = '{"x-tenant":"local-test"}';
      process.env.KONAE_OTLP_TRACES_SAMPLE_RATE = "0.5";
      process.env.KONAE_STARLING_CACHE = "/tmp/old-starling-cache";
      process.env.KONAE_STARLING_BUILDER = "/tmp/old-starling-builder";
      process.env.KONAE_SETUP_KEY = "must-not-pass";
      const settings = await initLocal(path.join(directory, "functions-app"), { name: "Functions probe" });
      const local = await localKernel(path.join(directory, "functions-app"), settings);
      expect(Object.fromEntries(names.slice(0, 6).map((name) => [name, local.env[name]]))).toEqual({
        KONAE_FUNCTIONS_RUNNER: "/tmp/functions-runner",
        KONAE_FUNCTIONS_RUNNER_KIND: "wasm",
        KONAE_FUNCTIONS_DEVELOPMENT: "1",
        KONAE_FUNCTIONS_CGROUP: "/tmp/functions-cgroup", KONAE_FUNCTIONS_UID: "20002", KONAE_FUNCTIONS_GID: "20002" });
      expect(local.env.KONAE_FUNCTIONS_PREPARER).toBe("/tmp/functions-prepare");
      expect(local.env.KONAE_FUNCTIONS_WASM_CACHE).toBe("/tmp/functions-cache");
      expect(local.env.KONAE_FUNCTIONS_WASM_CACHE_BYTES).toBe("4294967296");
      expect(local.env.KONAE_OTLP_TRACES_ENDPOINT).toBe("http://127.0.0.1:4318/v1/traces");
      expect(local.env.KONAE_OTLP_TRACES_HEADERS).toBe('{"x-tenant":"local-test"}');
      expect(local.env.KONAE_OTLP_TRACES_SAMPLE_RATE).toBe("0.5");
      expect("KONAE_STARLING_CACHE" in local.env).toBe(false);
      expect("KONAE_STARLING_BUILDER" in local.env).toBe(false);
      expect("KONAE_SETUP_KEY" in local.env).toBe(false);
    } finally {
      for (const [name, value] of Object.entries(saved)) {
        if (value === undefined) delete process.env[name]; else process.env[name] = value;
      }
    }
  });

  test("help names every command and every login flag, and an unknown command prints it", async () => {
    for (const word of ["login", "init", "dev", "build", "contract", "publish", "conform", "export", "--manage-users", "--export-data", "--verify-from", "--with-data", "--secret", "--key", "--inputs", "domain", "--deployment", "--set", "--clear", "pull", "sql", "events", "--prod", "--follow", "--json", "--events-port", "KONAE_KERNEL_BIN", "--file", "--reset", "--template", "tool", "--browser", "--no-open", "secret", "--use", "push", "hostname"]) expect(HELP).toContain(word);
    const run = cli("deploy");
    expect(await run.exited).toBe(1);
    expect(await new Response(run.stderr).text()).toContain("Unknown command deploy.\n\nUsage: konae <command> [options]");
  });

  test("help calls the address of an installation its installation URL and says what to put there", () => {
    expect(HELP).not.toContain("Kernel URL");
    expect(HELP).toContain("--url <installation URL>");
    expect(HELP).toContain("http://localhost:4173 under bun run dev:local");
    expect(HELP).toContain("http://app.localhost:8080 under Compose");
    expect(NO_INSTALLATION).not.toContain("Kernel URL");
    expect(Math.max(...HELP.split("\n").map((line) => line.length))).toBeLessThanOrEqual(125);
  });

  test("an operator command of the server binary is named as one, with where to run it", async () => {
    for (const name of ["owner-code-create", "owner-code-list", "owner-code-revoke", "owner-account-suspend", "owner-account-resume", "restore", "reconcile", "files-migrate"]) expect(SERVER_COMMANDS).toContain(name);
    expect(serverCommandMessage("owner-code-create")).toBe("owner-code-create is a command of the konae server binary, not of this CLI. Run KONAE_DATA_DIR=data/kernel-local kernel-rs/target/debug/konae owner-code-create for bun run dev:local, or docker compose exec --user konae kernel konae owner-code-create under Compose.");
    const run = cli("owner-code-create");
    expect(await run.exited).toBe(1);
    const said = await new Response(run.stderr).text();
    expect(said).toContain("owner-code-create is a command of the konae server binary, not of this CLI.");
    expect(said).toContain("docker compose exec --user konae kernel konae owner-code-create");
    expect(said).not.toContain("Unknown command");
    expect(said).not.toContain("Usage: bun run konae");
  });

  test("domain takes the Deployment from the id in konae.json, and refuses naming both ways when neither is given", async () => {
    answers.domain_read = { status: "none", generatedUrl: "http://notes.localhost" };
    const withUrl = (...args: string[]) => Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "konae.ts"), "domain", "--url", origin(), ...args], {
      env: {...process.env, KONAE_MCP_TOKEN: "token" }, stdout: "pipe", stderr: "pipe", cwd: tmpdir() });
    await writeFile(path.join(directory, "konae.json"), JSON.stringify({ id: "app_from_folder", name: "Notes", slug: "notes" }));
    const fromFolder = withUrl("--dir", directory);
    expect(await fromFolder.exited).toBe(0);
    expect(await new Response(fromFolder.stdout).text()).toContain("This app has no custom domain.");
    expect(calls.map((call) => [call.name, call.arguments.projectId])).toEqual([["domain_read", "app_from_folder"]]);
    calls.length = 0;
    const named = withUrl("--dir", directory, "--deployment", "dep_named");
    expect(await named.exited).toBe(0);
    expect(calls.map((call) => call.arguments.projectId)).toEqual(["dep_named"]);
    calls.length = 0;
    const neither = withUrl();
    expect(await neither.exited).toBe(1);
    const refusal = await new Response(neither.stderr).text();
    expect(refusal).toContain(DOMAIN_NEEDS_DEPLOYMENT);
    expect(refusal).toContain("--deployment <id>");
    expect(refusal).toContain("--dir <folder>");
    expect(calls).toEqual([]);
    expect(HELP).toContain("[--deployment <id>]");
  });

  test("domain checks the hostname by the Kernel's rules before domain_set and prints the TXT record", async () => {
    const calls: string[] = [];
    const expectedValues: unknown[] = [];
    const rules = { suffix: "apps.example.com", installationHosts: ["konae.example.com"] };
    let state: Record<string, unknown> = { hostname: null, status: "none", generatedUrl: "https://notes-1a2b3c.apps.example.com", rules };
    const client = {
      async call<T>(name: string, input: Record<string, unknown>): Promise<T> {
        calls.push(`${name} ${input.hostname ?? ""}`.trim());
        if (name === "domain_set") {
          expectedValues.push(input.expected);
          state = { ...state, hostname: input.hostname, status: calls.filter((call) => call.startsWith("domain_set")).length > 1 ? "active" : "pending",
            url: `https://${input.hostname}`, dns: "No TXT record at _konae.notes.example.org yet.",
            record: { type: "TXT", name: `_konae.${input.hostname}`, value: "konae-verify-abc" } };
        }
        if (name === "domain_clear") return { cleared: state.hostname, generatedUrl: state.generatedUrl } as T;
        return state as T;
      } };
    await expect(domainLocal(client, "d1", { set: "shop.apps.example.com" })).rejects.toThrow(
      "shop.apps.example.com is under this installation's app suffix apps.example.com, where Konae names apps itself. Move the app's generated hostname there with hostname_set, or name a hostname outside the suffix.");
    expect(calls).toEqual(["domain_read"]);
    expect(await domainLocal(client, "d1", { set: "Notes.Example.org" })).toEqual([
      "notes.example.org does not serve yet. No TXT record at _konae.notes.example.org yet.",
      'Add this record at your DNS provider: TXT _konae.notes.example.org "konae-verify-abc"',
      "Point notes.example.org at this installation's proxy, then run this command again with --set notes.example.org."]);
    expect(await domainLocal(client, "d1", { set: "notes.example.org" })).toEqual([
      "https://notes.example.org serves this app, next to https://notes-1a2b3c.apps.example.com. Your proxy must terminate TLS for notes.example.org and forward Host unchanged.",
    ]);
    expect(expectedValues).toEqual([null, "notes.example.org"]);
    expect(await domainLocal(client, "d1", { clear: true })).toEqual(["notes.example.org no longer serves this app. https://notes-1a2b3c.apps.example.com keeps answering."]);
  });

  test("hostname shows the generated address, moves it, and passes the Kernel's refusal through unchanged", async () => {
    const refusal = "other.apps.example.com is another app's address on this installation. Choose another name.";
    const client = {
      async call<T>(name: string, input: Record<string, unknown>): Promise<T> {
        if (name === "domain_read") return { generatedUrl: "https://notes-1a2b3c.apps.example.com" } as T;
        if (name === "project_inspect") return { deployment: { hostname: "notes-1a2b3c.apps.example.com" } } as T;
        if (input.name === "other") throw Error(refusal);
        expect(input.expected).toBe("notes-1a2b3c.apps.example.com");
        return { url: `https://${input.name}.apps.example.com`, changed: true, previousHostnames: ["notes-1a2b3c.apps.example.com"],
          googleCallback: `https://${input.name}.apps.example.com/_konae/auth/google/callback` } as T;
      } };
    expect(await hostnameLocal(client, "d1")).toEqual(["This app answers at https://notes-1a2b3c.apps.example.com."]);
    await expect(hostnameLocal(client, "d1", "other")).rejects.toThrow(refusal);
    expect(await hostnameLocal(client, "d1", "notes")).toEqual([
      "This app now answers at https://notes.apps.example.com. notes-1a2b3c.apps.example.com redirects there with a 308 and stays this app's.",
      "App users sign in again on the new name. If the app offers Google sign-in, add https://notes.apps.example.com/_konae/auth/google/callback to its Google client's redirect URIs. Give the new address to any service that calls the app's HTTP routes.",
    ]);
  });

  test("hostname changes on an unpublished project reach the Kernel refusal", async () => {
    const names: string[] = [];
    const client = { async call<T>(name: string): Promise<T> {
      names.push(name);
      if (name === "project_inspect") return { deployment: null } as T;
      throw Error("This project has no Deployment.");
    } };
    await expect(hostnameLocal(client, "app_test", "notes")).rejects.toThrow("This project has no Deployment.");
    expect(names).toEqual(["project_inspect", "hostname_set"]);
  });

  test("a post-publish contact email read failure does not undo the release", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    answers.project_inspect = { deployment: { id: "dep_1" }, sourcesRevision: 1 };
    failing.add("contact_email_read");
    const warnings: string[] = [];
    const config = { url: origin(), contactEmail: "owner@example.test", project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };
    await expect(publishLocal(directory, config, "token", (message) => warnings.push(message))).resolves.toMatchObject({ id: "dep_1", first: false });
    expect(calls.map((call) => call.name)).toContain("contact_email_read");
    expect(warnings[0]).toContain("Publish succeeded, but contact_email_read failed");
  });

  test("a later publish warns when konae.json names module settings", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    answers.project_inspect = { deployment: { id: "dep_1" }, sourcesRevision: 1 };
    const warnings: string[] = [];
    const config = { url: origin(), modules: { seo: { on: true } }, project: { id: "app_test", name: "Test", slug: "test", manifest: {} } };
    await publishLocal(directory, config, "token", (message) => warnings.push(message));
    expect(warnings).toContain("konae.json modules apply only to the first publish. This release keeps the Deployment's module state. Read it with modules_read and change it with module_set.");
  });

  test("a trailing --dir with no value is an error, not the current directory", async () => {
    const run = cli("build", "--dir");
    expect(await run.exited).toBe(1);
    expect(await new Response(run.stderr).text()).toContain("--dir needs a value");
  });

  test("init refuses a directory with files before it creates a project", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "mine");
    const run = cli("init", "--dir", directory);
    expect(await run.exited).toBe(1);
    expect(await new Response(run.stderr).text()).toContain("Refusing to overwrite app");
    expect(calls.map((call) => call.name)).not.toContain("project_create");
  });

  test("a first release keeps the folder's passkey method and invitation signup", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    const config = configOf({
      id: "app_test", name: "Test", slug: "test", manifest: {}, kernel: "test", visibility: "private",
      modules: { auth: { on: true } }, signupPolicy: { mode: "invitation", allowlist: [] }, signInMethods: ["passkey"],
    }, origin());
    await publishLocal(directory, config, "token");
    expect(releaseUpload()).toMatchObject({
      initialSignupPolicy: { mode: "invitation" }, initialSignInMethods: ["passkey"], visibility: "private",
    });
  });

  test("a first release sends konae.json's signup policy and keeps it out of the project manifest", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    const manifest = { visibility: "private", signupPolicy: { mode: "allowlist", allowlist: ["@example.test"] } };
    const modules = defaultModuleStates()!;
    modules.seo = { on: true, canonical: "path", image: null };
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest }, modules };
    const warnings: string[] = [];

    await publishLocal(directory, config, "token", (message) => warnings.push(message));

    const payload = releaseUpload();
    expect(payload.initialSignupPolicy).toEqual({ mode: "allowlist", allowlist: ["@example.test"] });
    expect(payload.initialModules).toEqual(modules);
    expect(payload.project.manifest).toEqual({ visibility: "private" });
    expect(calls.find((call) => call.name === "project_create")!.arguments.manifest).toEqual({ visibility: "private" });
    expect(calls.map((call) => call.name)).not.toContain("signup_policy_read");
    expect(warnings).toEqual([]);
  });

  test("a failed first build does not create a remote project", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "const = ;");
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: { visibility: "private" } } };
    await expect(publishLocal(directory, config, "token")).rejects.toThrow();
    expect(calls.map((call) => call.name)).not.toContain("project_create");
  });

  test("pendingPull clears only after dev imports the same package", async () => {
    const folder = await mkdtemp(path.join(tmpdir(), "konae-pull-marker-"));
    const manifest = { format: "konae-package", version: 1, packageId: "pkg_1", createdAt: 1, deploymentId: "dep_1", projectId: "app_1", visibility: "private", publishedRevision: 1, contents: [{ name: "database", size: 1, sha256: "a".repeat(64) }], excluded: [] };
    try {
      await mkdir(path.join(folder, ".konae/pull"), { recursive: true });
      await writeFile(path.join(folder, ".konae/pull/pull.json"), JSON.stringify({ manifest, from: "http://localhost", at: 1 }));
      expect(await pendingPull(folder)).toBeTruthy();
      await writeFile(path.join(folder, ".konae/pull-imported.json"), JSON.stringify({ packageId: "pkg_1" }));
      expect(await pendingPull(folder)).toBeUndefined();
    } finally { await rm(folder, { recursive: true, force: true }); } });

  test("a failed import leaves local data and reset records untouched", async () => {
    await mkdir(path.join(directory, "data"));
    await writeFile(path.join(directory, "data/database.sqlite"), "old-db");
    const pulled = await mockPulled(directory, "pkg_bad", "snapshot_bad");
    await expect(resetData(directory, { data: "kernel", run: async () => { throw Error("invalid import"); } }, pulled)).rejects.toThrow("invalid import");
    expect(await readFile(path.join(directory, "data/database.sqlite"), "utf8")).toBe("old-db");
    await expect(readFile(path.join(directory, ".konae/local-state.json"))).rejects.toThrow();
  });

  test("an empty reset keeps a recoverable backup and local secrets", async () => {
    await writeFile(path.join(directory, "konae.json"), JSON.stringify({ id: "app_test" }));
    await mkdir(path.join(directory, "data"));
    await writeFile(path.join(directory, "data/database.sqlite"), "old-db");
    await writeFile(path.join(directory, "data/secrets.sqlite"), "local-secrets");
    await writeFile(path.join(directory, "data/operator-note"), "keep in backup");
    const reset = await resetData(directory, { data: "kernel", run: async () => JSON.stringify({ callsRetired: 0, mailRetired: 0 }) }, undefined);
    expect(await readFile(path.join(directory, "data/secrets.sqlite"), "utf8")).toBe("local-secrets");
    expect(await readdir(path.join(directory, "data"))).toEqual(["secrets.sqlite"]);
    expect(await readFile(path.join(reset.backup, "data/database.sqlite"), "utf8")).toBe("old-db");
    expect(await readFile(path.join(reset.backup, "data/operator-note"), "utf8")).toBe("keep in backup");
    expect(JSON.parse(await readFile(path.join(directory, ".konae/local-state.json"), "utf8")).callsRetired).toBe(0);
  });

  test("repeated empty resets write distinct execution records", async () => {
    await writeFile(path.join(directory, "konae.json"), JSON.stringify({ id: "app_test" }));
    const kernel = { data: "kernel", run: async () => JSON.stringify({ callsRetired: 0, mailRetired: 0 }) };
    const first = await resetData(directory, kernel, undefined);
    const second = await resetData(directory, kernel, undefined);
    expect(second.executionId).not.toBe(first.executionId);
    expect(second.snapshotId).not.toBe(first.snapshotId);
    expect(JSON.parse(await readFile(path.join(directory, ".konae/local-state.json"), "utf8")).executionId).toBe(second.executionId);
  });

  test("a live local process prevents a competing lifecycle operation", async () => {
    const release = await acquireLocalLifecycleLock(directory);
    await expect(acquireLocalLifecycleLock(directory)).rejects.toThrow(`pid ${process.pid}`);
    await release();
    const releaseAgain = await acquireLocalLifecycleLock(directory);
    await releaseAgain();
  });

  test("SIGINT releases the lifecycle lock so the same app can restart", async () => {
    const folder = path.join(directory, "restart-app");
    await initLocal(folder, { name: "Restart app", template: "tasks" });
    const settings = JSON.parse(await readFile(path.join(folder, "konae.json"), "utf8"));
    settings.signupPolicy = { mode: "open" };
    await writeFile(path.join(folder, "konae.json"), JSON.stringify(settings));
    const binary = path.join(directory, "kernel-stub.js");
    const marker = path.join(folder, ".konae/kernel/stub-started");
    await writeFile(binary, `#!/usr/bin/env node
const fs = require("node:fs");
if (process.argv.includes("capabilities")) { console.log(JSON.stringify({executionTest:1})); process.exit(0); }
if (process.argv.includes("secret")) { process.stdout.write('{"secrets":[]}'); process.exit(0); }
if (process.argv.includes("test")) { process.stdout.write('{"callsRetired":0,"mailRetired":0}'); process.exit(0); }
fs.appendFileSync(process.env.KONAE_DATA_DIR + "/stub-started", "x");
console.error("SMTP intake listening on 127.0.0.1:2525.");
setTimeout(() => {
  console.log("Serving app at http://localhost:8898/");
  console.log("Kernel listening on 8898");
}, 150);
setInterval(() => {}, 1000);
`);
    await chmod(binary, 0o755);
    const launch = () => Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "konae.ts"), "dev", "--dir", folder, "--port", "8898", "--events-port", "0"], {
      env: {...process.env, KONAE_KERNEL_BIN: binary }, stdout: "pipe", stderr: "pipe" });
    const waitForStart = async (child?: ReturnType<typeof Bun.spawn>, output?: { stdout: string; stderr: string }) => {
      for (let attempt = 0; attempt < 200; attempt++) {
        if (await stat(marker).then(() => true, () => false)) return;
        if (child?.exitCode !== null && child?.exitCode !== undefined) throw Error(`The dev process exited ${child.exitCode}. ${output?.stderr ?? ""}`);
        await Bun.sleep(25);
      }
      throw Error(`The development Kernel did not start. stdout: ${output?.stdout ?? ""} stderr: ${output?.stderr ?? ""}`);
    };
    const drain = (child: ReturnType<typeof Bun.spawn>, output: { stdout: string; stderr: string }) => {
      void (async () => { for await (const chunk of child.stdout as ReadableStream<Uint8Array>) output.stdout += new TextDecoder().decode(chunk); })();
      void (async () => { for await (const chunk of child.stderr as ReadableStream<Uint8Array>) output.stderr += new TextDecoder().decode(chunk); })();
    };

    let child: ReturnType<typeof Bun.spawn> | undefined;
    let output = { stdout: "", stderr: "" };
    try {
      child = launch();
      drain(child, output);
      await waitForStart(child, output);
      expect(await stat(path.join(folder, ".konae/lifecycle.lock")).then(() => true)).toBe(true);
      child.kill("SIGINT");
      expect(await child.exited).toBe(130);
      expect(await stat(path.join(folder, ".konae/lifecycle.lock")).then(() => true, () => false)).toBe(false);

      await rm(marker, { force: true });
      output = { stdout: "", stderr: "" };
      child = launch();
      drain(child, output);
      await waitForStart(child, output);
      child.kill("SIGTERM");
      expect(await child.exited).toBe(143);
      expect(await stat(path.join(folder, ".konae/lifecycle.lock")).then(() => true, () => false)).toBe(false);
    } catch (error) {
      throw Error(`${error instanceof Error ? error.message : error}\nstdout: ${output.stdout}\nstderr: ${output.stderr}`);
    } finally {
      if (child && child.exitCode === null) { child.kill("SIGTERM"); await child.exited; }
    }
  }, 30_000);

  test("SIGINT during a delayed reload waits for the build and never starts another Kernel", async () => {
    const folder = path.join(directory, "reload-app");
    await initLocal(folder, { name: "Reload app", template: "tasks" });
    const settings = JSON.parse(await readFile(path.join(folder, "konae.json"), "utf8"));
    settings.signupPolicy = { mode: "open" };
    await writeFile(path.join(folder, "konae.json"), JSON.stringify(settings));
    await mkdir(path.join(folder, "node_modules"));
    await mkdir(path.join(folder, "scripts"), { recursive: true });
    await writeFile(path.join(folder, "package.json"), JSON.stringify({ name: "reload-app", private: true, scripts: { build: "node scripts/delayed-build.mjs" } }));
    const hold = path.join(folder, ".konae/hold-build");
    const finished = path.join(folder, ".konae/build-finished");
    await writeFile(path.join(folder, "scripts/delayed-build.mjs"), `import { appendFileSync, existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
appendFileSync(".konae/build-runs", "build\\n");
const deadline = Date.now() + 10000;
while (existsSync(".konae/hold-build")) {
  if (Date.now() >= deadline) throw Error("The test did not release the build.");
  await new Promise(resolve => setTimeout(resolve, 20));
}
writeFileSync("konae.json", readFileSync("konae.json"));
mkdirSync("app/public", { recursive: true });
writeFileSync("app/public/generated.txt", String(Date.now()));
writeFileSync("app/public/node_modules-report.json", JSON.stringify({ builtAt: Date.now() }));
mkdirSync("dist", { recursive: true });
writeFileSync("dist/index.html", "<html><body>reload</body></html>");
appendFileSync(".konae/build-finished", "x");
`);
    const binary = path.join(directory, "reload-kernel-stub.js");
    const started = path.join(folder, ".konae/kernel/stub-started");
    const pids = path.join(folder, ".konae/kernel/stub-pids");
    await writeFile(binary, `#!/usr/bin/env node
const fs = require("node:fs");
if (process.argv.includes("capabilities")) { process.stdout.write('{"executionTest":1}'); process.exit(0); }
if (process.argv.includes("secret")) { process.stdout.write('{"secrets":[]}'); process.exit(0); }
if (process.argv.includes("test")) { process.stdout.write('{"callsRetired":0,"mailRetired":0}'); process.exit(0); }
fs.appendFileSync(process.env.KONAE_DATA_DIR + "/stub-pids", String(process.pid) + "\\n");
fs.appendFileSync(process.env.KONAE_DATA_DIR + "/stub-started", "x");
console.log("Serving app at http://localhost:8899/");
console.log("Kernel listening on 8899");
setInterval(() => {}, 1000);
`);
    await chmod(binary, 0o755);
    const launch = () => Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "konae.ts"), "dev", "--dir", folder, "--port", "8899", "--events-port", "0"], {
      env: {...process.env, KONAE_KERNEL_BIN: binary }, stdout: "pipe", stderr: "pipe" });
    const track = (child: ReturnType<typeof Bun.spawn>) => {
      const output = { stdout: "", stderr: "" };
      void (async () => { for await (const chunk of child.stdout as ReadableStream<Uint8Array>) output.stdout += new TextDecoder().decode(chunk); })();
      void (async () => { for await (const chunk of child.stderr as ReadableStream<Uint8Array>) output.stderr += new TextDecoder().decode(chunk); })();
      return output;
    };
    const waitFor = async (condition: () => Promise<boolean>, child: ReturnType<typeof Bun.spawn>, output: { stdout: string; stderr: string }) => {
      for (let attempt = 0; attempt < 240; attempt++) {
        if (await condition()) return;
        if (child.exitCode !== null) throw Error(`dev exited ${child.exitCode}; stdout: ${output.stdout}; stderr: ${output.stderr}`);
        await Bun.sleep(25);
      }
      throw Error(`Timed out waiting for dev; stdout: ${output.stdout}; stderr: ${output.stderr}`);
    };
    const pidsAreStopped = async () => {
      const values = (await readFile(pids, "utf8").catch(() => "")).trim().split(/\s+/).filter(Boolean).map(Number);
      return values.every((pid) => {
        try { process.kill(pid, 0); return false; }
        catch (error) { return (error as NodeJS.ErrnoException).code === "ESRCH"; }
      });
    };
    let child: ReturnType<typeof Bun.spawn> | undefined;
    let output = { stdout: "", stderr: "" };
    try {
      child = launch();
      output = track(child);
      await waitFor(async () => await stat(started).then(() => true, () => false), child, output);
      await waitFor(async () => await stat(path.join(folder, ".konae/dev.json")).then(() => true, () => false), child, output);
      await writeFile(path.join(folder, "konae.json"), JSON.stringify(settings));
      await Bun.sleep(700);
      expect((await readFile(path.join(folder, ".konae/build-runs"), "utf8")).trim().split("\n")).toHaveLength(1);

      await writeFile(hold, "");
      await writeFile(path.join(folder, "app/index.html"), "<main>changed</main>");
      await waitFor(async () => (await readFile(path.join(folder, ".konae/build-runs"), "utf8").catch(() => "")).trim().split("\n").length >= 2, child, output);
      child.kill("SIGINT");
      await rm(hold);
      expect(await child.exited).toBe(130);
      expect(await readFile(finished, "utf8")).toBe("xx");
      expect(await stat(path.join(folder, ".konae/lifecycle.lock")).then(() => true, () => false)).toBe(false);
      expect((await readFile(started, "utf8")).length).toBe(1);
      expect(await pidsAreStopped()).toBe(true);

      await rm(started, { force: true });
      child = launch();
      output = track(child);
      await waitFor(async () => await stat(started).then(() => true, () => false), child, output);
      expect(await stat(path.join(folder, ".konae/lifecycle.lock")).then(() => true)).toBe(true);
      expect((await readFile(pids, "utf8")).trim().split("\n")).toHaveLength(2);
      child.kill("SIGTERM");
      expect(await child.exited).toBe(143);
      expect(await pidsAreStopped()).toBe(true);

      await rm(started, { force: true });
      await writeFile(hold, "");
      child = launch();
      output = track(child);
      await waitFor(async () => (await readFile(path.join(folder, ".konae/build-runs"), "utf8").catch(() => "")).trim().split("\n").length >= 4, child, output);
      child.kill("SIGTERM");
      await rm(hold);
      expect(await child.exited).toBe(143);
      expect(await readFile(finished, "utf8")).toBe("xxxx");
      expect(await stat(started).then(() => true, () => false)).toBe(false);
      expect(await stat(path.join(folder, ".konae/lifecycle.lock")).then(() => true, () => false)).toBe(false);
      expect((await readFile(pids, "utf8")).trim().split("\n")).toHaveLength(2);
      expect(await pidsAreStopped()).toBe(true);
    } finally {
      await rm(hold, { force: true });
      if (child && child.exitCode === null) { child.kill("SIGTERM"); await child.exited; }
    }
  }, 30_000);

  test("a legacy dev build reads its own copy while the app sources are edited", async () => {
    const folder = path.join(directory, "legacy-source-edit");
    await initLocal(folder, { name: "Legacy source edit", template: "tasks" });
    await mkdir(path.join(folder, "node_modules/@fixture"), { recursive: true });
    await mkdir(path.join(folder, "packages/theme"), { recursive: true });
    await mkdir(path.join(folder, "tools/layout"), { recursive: true });
    await mkdir(path.join(folder, "dist"), { recursive: true });
    await mkdir(path.join(folder, ".konae"), { recursive: true });
    await writeFile(path.join(folder, "packages/theme/package.json"), '{"exports":"./index.mjs"}');
    const theme = path.join(folder, "packages/theme/index.mjs");
    await writeFile(theme, 'export default "theme A";');
    await symlink("../../packages/theme", path.join(folder, "node_modules/@fixture/theme"), "dir");
    const app = path.join(folder, "app/index.html");
    const hidden = path.join(folder, "app/.layout");
    const page = path.join(folder, "dist/index.html");
    await writeFile(app, "<main>source A</main>");
    await writeFile(hidden, "layout A");
    await symlink(hidden, path.join(folder, "tools/layout/current"));
    await writeFile(page, "<main>last good build</main>");
    await writeFile(path.join(folder, "package.json"), JSON.stringify({ private: true, scripts: { build: "node scripts/build.mjs" } }));
    const recipe = `import { mkdir, readFile, stat, writeFile } from "node:fs/promises";
await writeFile(".konae/recipe-started", "");
for (let attempt = 0; attempt < 160; attempt++) {
  if (await stat(".konae/continue-recipe").catch(() => undefined)) break;
  await new Promise(resolve => setTimeout(resolve, 25));
}
const { default: theme } = await import("@fixture/theme");
const layout = await readFile("tools/layout/current", "utf8");
const actions = JSON.parse(await readFile("app/actions.json", "utf8"));
const firstAction = Object.keys(actions.actions)[0];
actions.actions["notes.generated"] = actions.actions[firstAction];
delete actions.actions[firstAction];
await writeFile("app/actions.json", JSON.stringify(actions));
await mkdir("dist");
await writeFile("dist/index.html", (await readFile("app/index.html")) + "<aside>" + layout + " " + theme + "</aside>");
`;
    const script = path.join(folder, "scripts/build.mjs");
    await writeFile(script, recipe);
    const result = buildLocal(folder, { development: true });
    try {
      const marker = path.join(folder, ".konae/recipe-started");
      for (let attempt = 0; attempt < 200 && !existsSync(marker); attempt++) await Bun.sleep(20);
      expect(existsSync(marker)).toBe(true);
      await writeFile(app, "<main>source B</main>");
      await writeFile(hidden, "layout B");
      await writeFile(theme, 'export default "theme B";');
    } finally {
      await writeFile(path.join(folder, ".konae/continue-recipe"), "");
      await result;
    }
    const first = await result;
    expect(first.source.files["index.html"]).toBe("<main>source A</main>");
    expect(first.source.files["actions.json"]).toContain("notes.generated");
    expect(await readFile(path.join(folder, "app/actions.json"), "utf8")).not.toContain("notes.generated");
    expect(await readFile(page, "utf8")).toBe("<main>source A</main><aside>layout A theme A</aside>");
    const retry = await buildLocal(folder, { development: true });
    expect(retry.source.files["index.html"]).toBe("<main>source B</main>");
    expect(await readFile(page, "utf8")).toBe("<main>source B</main><aside>layout B theme B</aside>");
    expect(await readFile(script, "utf8")).toBe(recipe);
  }, 20_000);

  test("a failed effect retirement restores app data and both local queues", async () => {
    await writeFile(path.join(directory, "konae.json"), JSON.stringify({ id: "app_test" }));
    await mkdir(path.join(directory, "data"));
    await mkdir(path.join(directory, "kernel"));
    const createQueue = (file: string, value: string) => {
      const db = new Database(file);
      db.exec("PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0; CREATE TABLE reset_probe(value TEXT);");
      db.query("INSERT INTO reset_probe VALUES (?)").run(value);
      db.close();
    };
    const readQueue = (file: string) => {
      const db = new Database(file);
      const result = db.query("SELECT value FROM reset_probe").get() as { value: string };
      db.close();
      return result.value;
    };
    createQueue(path.join(directory, "data/database.sqlite"), "app before");
    createQueue(path.join(directory, "kernel/konae.sqlite"), "installation before");
    createQueue(path.join(directory, "kernel/mail.sqlite"), "mail before");
    createQueue(path.join(directory, "kernel/mail-test.sqlite"), "test mail before");
    createQueue(path.join(directory, "kernel/calls.sqlite"), "calls before");
    await writeFile(path.join(directory, "kernel/mail-testbox.jsonl"), "test mailbox before");
    const kernel = {
      data: path.join(directory, "kernel"),
      async run(args: string[]) {
        if (args[0] === "import") {
          const db = new Database(path.join(directory, "data/database.sqlite"));
          db.query("UPDATE reset_probe SET value = 'imported'").run();
          db.close();
          return JSON.stringify({ backup: { id: "kernel-backup" } });
        }
        if (args[0] === "test") {
          for (const file of ["konae.sqlite", "mail.sqlite", "mail-test.sqlite", "calls.sqlite"]) {
            const db = new Database(path.join(directory, "kernel", file));
            db.query("UPDATE reset_probe SET value = 'retired'").run();
            db.close();
          }
          throw Error("retirement stopped");
        }
        throw Error(`Unexpected command ${args.join(" ")}`);
      } };
    const pulled = await mockPulled(directory, "package_1", "snapshot_1");
    await expect(resetData(directory, kernel, pulled)).rejects.toThrow("retirement stopped");
    expect(readQueue(path.join(directory, "data/database.sqlite"))).toBe("app before");
    expect(readQueue(path.join(directory, "kernel/konae.sqlite"))).toBe("installation before");
    expect(readQueue(path.join(directory, "kernel/mail.sqlite"))).toBe("mail before");
    expect(readQueue(path.join(directory, "kernel/mail-test.sqlite"))).toBe("test mail before");
    expect(await readFile(path.join(directory, "kernel/mail-testbox.jsonl"), "utf8")).toBe("test mailbox before");
    expect(readQueue(path.join(directory, "kernel/calls.sqlite"))).toBe("calls before");
    await expect(readFile(path.join(directory, ".konae/local-state.json"))).rejects.toThrow();
  });

  test("a successful reset records the snapshot and keeps data and queue recovery copies", async () => {
    await writeFile(path.join(directory, "konae.json"), JSON.stringify({ id: "app_test" }));
    await mkdir(path.join(directory, "data"));
    await mkdir(path.join(directory, "kernel"));
    await writeFile(path.join(directory, "data/database.sqlite"), "before");
    await writeFile(path.join(directory, "kernel/mail.sqlite"), "mail before");
    await writeFile(path.join(directory, "kernel/mail-test.sqlite"), "test mail before");
    await writeFile(path.join(directory, "kernel/mail-testbox.jsonl"), "test mailbox before");
    await writeFile(path.join(directory, "kernel/calls.sqlite"), "calls before");
    const commands: string[] = [];
    const kernel = {
      data: path.join(directory, "kernel"), async run(args: string[]) { commands.push(args.join(" "));
        if (args[0] === "import") {
          await writeFile(path.join(directory, "data/database.sqlite"), "imported");
          return JSON.stringify({ backup: { id: "kernel-backup" } });
        }
        if (args[0] === "test") return JSON.stringify({ callsRetired: 2, mailRetired: 3 });
        throw Error(`Unexpected command ${args.join(" ")}`);
      } };
    const pulled = await mockPulled(directory, "package_2", "snapshot_2");
    const reset = await resetData(directory, kernel, pulled);
    expect(commands.map((command) => command.split(" ")[0])).toEqual(["import", "test"]);
    expect(await readFile(path.join(reset.backup, "data/database.sqlite"), "utf8")).toBe("before");
    expect(await readFile(path.join(reset.backup, "queues/mail.sqlite"), "utf8")).toBe("mail before");
    expect(await readFile(path.join(reset.backup, "queues/mail-test.sqlite"), "utf8")).toBe("test mail before");
    expect(await readFile(path.join(reset.backup, "queues/mail-testbox.jsonl"), "utf8")).toBe("test mailbox before");
    expect(await readFile(path.join(reset.backup, "queues/calls.sqlite"), "utf8")).toBe("calls before");
    expect(JSON.parse(await readFile(path.join(directory, ".konae/local-state.json"), "utf8"))).toMatchObject({ snapshotId: "snapshot_2", callsRetired: 2, mailRetired: 3 });
    expect(JSON.parse(await readFile(path.join(directory, ".konae/pull-imported.json"), "utf8"))).toMatchObject({ packageId: "package_2", snapshotId: "snapshot_2", executionId: reset.executionId });
  });

  test("push refuses while the folder holds an unimported pull", async () => {
    const manifest = { format: "konae-package", version: 1, packageId: "pkg_waiting", createdAt: 1, deploymentId: "dep_1", projectId: "app_test", visibility: "private", publishedRevision: 1, contents: [{ name: "database", size: 1, sha256: "b".repeat(64) }], excluded: [] };
    await writeFile(path.join(directory, "konae.json"), JSON.stringify({ id: "app_test", name: "Test", slug: "test", manifest: {}, visibility: "private", signupPolicy: { mode: "invitation", allowlist: [] }, signInMethods: ["password"], kernel: "0.8.0" }));
    await mkdir(path.join(directory, ".konae/pull"), { recursive: true });
    await writeFile(path.join(directory, ".konae/pull/pull.json"), JSON.stringify({ manifest, from: origin(), at: 1 }));
    const run = cli("push", "--dir", directory);
    const [exit, stderr] = await Promise.all([run.exited, new Response(run.stderr).text()]);
    expect(exit).toBe(1);
    expect(stderr).toContain("Run dev --reset before push");
    expect(calls).toHaveLength(0);
  });

  test("a republish sends no policy and warns, without failing, when the app has another", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    answers.project_inspect = { deployment: { id: "dep_1", signupPolicy: { mode: "open", allowlist: [] } } };
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: { signupPolicy: { mode: "invitation" } } } };
    const warnings: string[] = [];

    const receipt = await publishLocal(directory, config, "token", (message) => warnings.push(message));

    expect(receipt.url).toBe("http://test.localhost/");
    expect(releaseUpload()).not.toHaveProperty("initialSignupPolicy");
    expect(releaseUpload()).not.toHaveProperty("initialModules");
    expect(calls.find((call) => call.name === "project_inspect")!.arguments).toEqual({ projectId: "app_test" });
    expect(warnings).toEqual([
      "konae.json asks for signup Invitation only, but this app has Open. A publish sets the policy only on the first release and never changes who may join afterwards. Change it in the editor's Settings > Access > Users, or use module_set on auth with a credential that holds manage_users.",
    ]);

    for (const answer of [{ mode: "invitation", allowlist: ["kept@example.test"] }, { mode: "closed", allowlist: [] }, undefined]) {
      warnings.length = 0;
      answers.project_inspect = { deployment: { id: "dep_1", ...(answer ? { signupPolicy: answer } : {}) } };
      expect((await publishLocal(directory, config, "token", (message) => warnings.push(message))).url).toBe("http://test.localhost/");
      expect(warnings).toEqual([]);
    }
  });

  test("an allowlist differs when its entries do, ignoring case and order", () => {
    const wanted = { mode: "allowlist" as const, allowlist: ["B@example.test", "@team.test"] };
    expect(signupPolicyWarning(wanted, { mode: "allowlist", allowlist: ["@team.test", "b@example.test"] })).toBeUndefined();
    expect(signupPolicyWarning(wanted, { mode: "allowlist", allowlist: ["@team.test"] })).toContain("but this app has Allowlist (@team.test)");
  });

  test("a signup policy konae.json cannot hold is refused before anything is sent", async () => {
    expect(manifestSignupPolicy({})).toBeUndefined();
    expect(manifestSignupPolicy({ signupPolicy: { mode: "invitation" } })).toEqual({ mode: "invitation", allowlist: [] });
    expect(manifestSignupPolicy({ signupPolicy: { mode: "closed" } })).toEqual({ mode: "invitation", allowlist: [] });
    const open = { mode: "open" as const, allowlist: [] };
    expect(manifestSignupPolicy({ signupPolicy: { ...open, passkeys: true } })).toEqual({ ...open, passkeys: true });
    expect(() => manifestSignupPolicy({ signupPolicy: { ...open, passkeys: "yes" } })).toThrow("must be true or false");
    expect(signupPolicyWarning({ ...open, passkeys: true }, open)).toContain("Open with passkey-only accounts, but this app has Open.");
    expect(signupPolicyWarning({ ...open, passkeys: true }, { ...open, passkeys: true })).toBeUndefined();
    expect(() => manifestSignupPolicy({ signupPolicy: { mode: "members" } })).toThrow('konae.json signupPolicy.mode must be "open", "invitation" or "allowlist"');
    expect(() => manifestSignupPolicy({ signupPolicy: { mode: "members" } })).not.toThrow("project.manifest");
    expect(() => manifestSignupPolicy({ signupPolicy: { mode: "allowlist", allowlist: "@example.test" } })).toThrow("must be a list of emails and @domains");
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    const config = { url: origin(), project: { id: "app_test", name: "Test", slug: "test", manifest: { signupPolicy: "invitation" } } };
    await expect(publishLocal(directory, config, "token")).rejects.toThrow("signupPolicy.mode");
    expect(calls).toEqual([]);
  });

  test("init writes a private app that admits the people its owner invites", async () => {
    await rm(path.join(directory, "app"), { recursive: true });
    const run = cli("init", "--dir", directory);
    expect(await run.exited).toBe(0);
    const written = JSON.parse(await readFile(path.join(directory, "konae.json"), "utf8"));
    expect(written).toMatchObject({ visibility: "private", signupPolicy: { mode: "invitation" }, signInMethods: ["password"] });
  });

  test("init writes the app folder and needs no Kernel and no credential", async () => {
    await rm(path.join(directory, "app"), { recursive: true });
    const run = Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "konae.ts"), "init", "--dir", directory, "--name", "Field Notes!"], {
      env: Object.fromEntries(Object.entries(process.env).filter(([key]) => !key.startsWith("KONAE_"))) as Record<string, string>, stdout: "pipe", stderr: "pipe",
    });
    expect(await run.exited).toBe(0);
    expect(calls).toEqual([]);
    const written = JSON.parse(await readFile(path.join(directory, "konae.json"), "utf8"));
    expect(written.url).toBeUndefined();
    expect(written).toMatchObject({ name: "Field Notes!", slug: "field-notes", kernel: rootPackage.version });
    expect(written.id).toMatch(/^app_[0-9a-f-]{36}$/);
    for (const file of ["index.html", "styles.css", "app.js", "schema.sql", "actions.json"]) expect((await readFile(path.join(directory, "app", file), "utf8")).length).toBeGreaterThan(0);
    for (const file of ["AGENTS.md", "action-contract.md", "actions.d.ts", "compose.yaml", ".env.example", "package.json", "scripts/build.mjs", "scripts/static-artifact.mjs", "scripts/runtime.js"]) {
      expect((await readFile(path.join(directory, file), "utf8")).length).toBeGreaterThan(0);
    }
    expect(await readFile(path.join(directory, ".gitignore"), "utf8")).toContain("data/");
  });

  test("init takes the editor's templates by id and refuses another before it writes", async () => {
    expect([...INIT_TEMPLATES]).toEqual(templateChoices.map((choice) => choice.id));
    expect(await readFile(path.join(import.meta.dir, "..", PROJECT_TEMPLATES_FILE), "utf8"), "Run bun run templates:render.").toBe(renderProjectTemplates());
    await rm(path.join(directory, "app"), { recursive: true });
    const run = cli("init", "--dir", directory, "--template", "blog");
    expect(await run.exited).toBe(1);
    expect(await new Response(run.stderr).text()).toContain("Unknown template blog. Choose one of: tasks, notes, members");
    await expect(readFile(path.join(directory, "konae.json"), "utf8")).rejects.toThrow();
    expect(await cli("init", "--dir", directory, "--template", "tasks").exited).toBe(0);
    expect(JSON.parse(await readFile(path.join(directory, "konae.json"), "utf8")).visibility).toBe("public");
  });

  test("a publish goes to --url or the installation login saved", async () => {
    await writeFile(path.join(directory, "app", "app.js"), "console.log('hi');");
    const settings = { id: "app_test", name: "Test", slug: "test", visibility: "private", signupPolicy: { mode: "invitation", allowlist: [] }, signInMethods: ["password"], kernel: "0.1.0", manifest: { version: 1 } };
    const config = { project: { id: "app_test", name: "Test", slug: "test", manifest: { version: 1, visibility: "private" } } };
    await writeFile(path.join(directory, "konae.json"), JSON.stringify(settings));
    await expect(publishLocal(directory, config, "token")).rejects.toThrow(NO_INSTALLATION);
    const refused = cli("publish", "--dir", directory);
    expect(await refused.exited).toBe(1);
    expect(await new Response(refused.stderr).text()).toContain(NO_INSTALLATION);
    expect(calls).toEqual([]);

    await mkdir(path.join(directory, ".konae"));
    await writeFile(path.join(directory, ".konae/credentials.json"), JSON.stringify({ url: origin(), token: "token" }));
    expect(await cli("publish", "--dir", directory).exited).toBe(0);
    expect(calls.map((call) => call.name)).toContain("release_apply");
    expect(JSON.parse(await readFile(path.join(directory, "konae.json"), "utf8"))).toEqual(settings);
  });

  test("sql and events read the local app through the kernel binary unless --prod, and say so when there is none", async () => {
    await writeFile(path.join(directory, "konae.json"), JSON.stringify({ id: "app_test", name: "Test", slug: "test", visibility: "private", signupPolicy: { mode: "invitation" }, signInMethods: ["password"], kernel: "0.1.0", manifest: {} }));
    for (const command of [["sql", "SELECT 1"], ["events"]]) {
      const run = Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "konae.ts"), command[0], "--dir", directory, ...command.slice(1)], {
        env: {...process.env, KONAE_MCP_TOKEN: "token", KONAE_KERNEL_BIN: path.join(directory, "no-kernel") }, stdout: "pipe", stderr: "pipe" });
      expect(await run.exited).toBe(1);
      expect(await new Response(run.stderr).text()).toContain(`No kernel binary at ${path.join(directory, "no-kernel")}`);
    }
    expect(calls).toEqual([]);
    answers.project_inspect = { deployment: { id: "dep_1" } };
    await mkdir(path.join(directory, ".konae"));
    await writeFile(path.join(directory, ".konae/credentials.json"), JSON.stringify({ url: origin(), token: "token" }));
    expect(await cli("sql", "--dir", directory, "--prod", "SELECT 1").exited).toBe(0);
    expect(calls.find((call) => call.name === "database_execute")!.arguments).toEqual({ projectId: "dep_1", operation: "sql", input: { sql: "SELECT 1" } });
    const empty = cli("sql", "--dir", directory);
    expect(await empty.exited).toBe(1);
    expect(await new Response(empty.stderr).text()).toContain("Give the statement in quotes or with --file");
    answers.usage_summary = { usage: { days: [] }, metrics: [], actions: [] };
    answers.calls_read = { calls: [] };
    answers.notices_read = { notices: [] };
    answers.signals_read = { signals: [{ name: "order.placed", at: 5, properties: { total: 3 } }] };
    calls.length = 0;
    const events = cli("events", "--dir", directory, "--prod", "--json", "--days", "3");
    expect(await events.exited).toBe(0);
    expect(JSON.parse(await new Response(events.stdout).text())).toMatchObject({ kind: "signal", title: "Signal order.placed" });
    expect(calls.filter((call) => call.name !== "project_inspect")).toEqual(expect.arrayContaining([
      { name: "usage_summary", arguments: { projectId: "dep_1", ...usageRange(3) } },
      { name: "calls_read", arguments: { projectId: "dep_1" } },
      { name: "notices_read", arguments: { projectId: "dep_1" } }, { name: "signals_read", arguments: { projectId: "dep_1" } }]));
  });

  test("events lists a development mailbox line as mail, with its recipient and text, and only the Deployment's own", () => {
    const mailbox = [
      JSON.stringify({ to: "owner@app.test", purpose: "notify", scope: "deployment:dep_1", action: "messages.send", subject: "New message", text: "Ana wrote:\nHola\n" }),
      JSON.stringify({ to: "ana@app.test", purpose: "recovery", scope: "deployment:dep_1", link: "http://app.localhost/_konae/account#recovery=abc" }),
      JSON.stringify({ to: "other@app.test", purpose: "notify", scope: "deployment:dep_2", action: "x", subject: "s", text: "t" }),
      JSON.stringify({ to: "creator@app.test", purpose: "verification", scope: "creator", link: "http://localhost/#verification=abc" }),
      "not json"].join("\n");
    const seen = new Map<number, number>();
    const events = mailEvents(mailbox, "dep_1", seen, 1_000);
    expect(events.map((event) => event.title)).toEqual(["Email from messages.send to owner@app.test", "Account email (recovery) to ana@app.test"]);
    expect(events[1].mail!.link).toContain("#recovery=abc");
    expect(mailEvents(mailbox, "dep_1", seen, 9_000).map((event) => event.at)).toEqual([1_000, 1_000]);
    expect(formatEvent(events[0])).toBe("00:00:01  mail      Email from messages.send to owner@app.test  (New message)\n          Written to the development mailbox. Nothing was sent.\n          | Ana wrote:\n          | Hola");
  });

  test("the events page answers on this machine with the mail and the Kernel's own record, and names a Kernel that fails", async () => {
    const mailbox = path.join(directory, "mailbox.jsonl");
    await writeFile(mailbox, `${JSON.stringify({ to: "owner@app.test", purpose: "notify", scope: "deployment:dep_1", action: "messages.send", subject: "New message", text: "<b>Hola</b>" })}\n`);
    let failing = false;
    const read: ReadRecord = async () => {
      if (failing) throw Error("The Kernel stopped.");
      return { summary: { usage: { days: [] }, metrics: [], actions: [] }, calls: [], notices: [], signals: [{ name: "order.placed", at: 5, properties: { total: 3 } }] } as unknown as Sources;
    };
    const feed = serveEvents(read, "dep_1", mailbox, 0);
    try {
      expect(new URL(feed.url).hostname).toBe("localhost");
      const page = await fetch(feed.url);
      expect(page.headers.get("content-security-policy")).toContain("default-src 'none'");
      const pageText = await page.clone().text();
      expect(pageText).not.toContain("innerHTML");
      const feedAddress = new URL(feed.url); const control = new URLSearchParams(feedAddress.hash.slice(1)).get("control")!; feedAddress.hash = ""; feedAddress.pathname = "/events.json";
      const eventsResponse = await fetch(feedAddress, { headers: { "X-Konae-Control": control } });
      const events = await eventsResponse.json() as { kind: string; title: string; mail?: { text: string } }[];
      expect(events.map((event) => event.kind)).toEqual(["signal", "mail"]);
      expect(events[1]).toMatchObject({ title: "Email from messages.send to owner@app.test", mail: { text: "<b>Hola</b>" } });
      expect(await eventsResponse.headers.get("cache-control")).toBe("no-store");
      expect((await fetch(feedAddress)).status).toBe(403);
      expect((await fetch(feedAddress, { headers: { "X-Konae-Control": control, Origin: "http://evil.test" } })).status).toBe(403);
      expect((await fetch(feedAddress, { headers: { "X-Konae-Control": control, Host: "evil.test" } })).status).toBe(403);
      expect(pageText).toContain("X-Konae-Control");
      expect(pageText).not.toContain(control);
      failing = true;
      const failed = await fetch(feedAddress, { headers: { "X-Konae-Control": control } });
      expect(failed.status).toBe(502);
      expect(await failed.json()).toEqual({ error: "The Kernel stopped." });
      expect((await fetch(new URL("other", feedAddress))).status).toBe(403);
    } finally { feed.stop(); }
  });

  test("test replies enforce response numbers and scenarios refuse ambiguous matches", async () => {
    const received: string[] = [];
    const runner = { run: async (_args: string[], input?: string) => { received.push(input || ""); return JSON.stringify({ accepted: true }); } };
    await expect(testReply(runner, "call-a", JSON.stringify({ responseNumber: 0, status: 200, body: {} }))).rejects.toThrow("positive responseNumber");
    await expect(testReply(runner, "call-a", "null")).rejects.toThrow("Reply JSON must be a JSON object");
    await expect(testReply(runner, "call-a", JSON.stringify({ responseNumber: 1, status: 200, body: {}, extra: true }))).rejects.toThrow("unknown field");
    expect(await testReply({ run: async () => JSON.stringify({ accepted: false }) }, "call-a", JSON.stringify({ responseNumber: 1, error: "timeout" }))).toEqual({ accepted: false });
    await expect(testReply({ run: async () => "null" }, "call-a", JSON.stringify({ responseNumber: 1, error: "timeout" }))).rejects.toThrow("Kernel reply result must be a JSON object");
    await expect(testReply({ run: async () => JSON.stringify({ accepted: "yes" }) }, "call-a", JSON.stringify({ responseNumber: 1, error: "timeout" }))).rejects.toThrow("accepted boolean");
    expect(localResetSummary({ executionId: "exec-1", snapshotId: "snap-1", resetAt: 1, callsRetired: 2, mailRetired: 3, backup: "/private/host/path" })).toEqual({ executionId: "exec-1", snapshotId: "snap-1", resetAt: 1, callsRetired: 2, mailRetired: 3 });
    expect(localResetSummary({ executionId: "exec-1", snapshotId: "snap-1", resetAt: "bad", callsRetired: 2, mailRetired: 3 })).toBeUndefined();
    const controls = testControls({ run: async (args) => args[1] === "status" ? JSON.stringify({ mode: "test", pausedSchedules: [] }) : JSON.stringify({ calls: [] }) }, async () => ({ executionId: "exec-1", snapshotId: "snap-1", resetAt: 1, callsRetired: 2, mailRetired: 3 }));
    expect(await controls.status()).toEqual({ mode: "test", pausedSchedules: [], localState: { executionId: "exec-1", snapshotId: "snap-1", resetAt: 1, callsRetired: 2, mailRetired: 3 } });
    const directory = await mkdtemp(path.join(tmpdir(), "konae-scenario-"));
    try {
      const filename = path.join(directory, "scenario.json");
      await writeFile(filename, JSON.stringify({ version: 1, responses: [{ action: "mail.send", match: {}, response: { responseNumber: 2, status: 200, body: {} } }] }));
      const ambiguous = { run: async () => JSON.stringify({ calls: [
        { callId: "c1", action: "mail.send", responseNumber: 2, awaitingAt: 4 },
        { callId: "c2", action: "mail.send", responseNumber: 2, awaitingAt: 5 }] }) };
      await expect(runScenario(ambiguous, filename)).rejects.toThrow("matched 2 awaiting calls");
      const backoffUntil = Date.now() + 60_000;
      const backoff = { run: async () => JSON.stringify({ calls: [{ callId: "retry-1", action: "mail.send", responseNumber: 2, state: "pending", awaitingAt: null, nextAttemptAt: backoffUntil }] }) };
      let retryRefusal: ScenarioRefusal | undefined;
      try { await runScenario(backoff, filename); } catch (error) { if (error instanceof ScenarioRefusal) retryRefusal = error; else throw error; }
      expect(retryRefusal?.message).toContain("retry for mail.send is pending");
      expect(retryRefusal?.result.pending).toMatchObject([{ callId: "retry-1", nextAttemptAt: backoffUntil }]);
      await writeFile(filename, JSON.stringify({ version: 1, responses: [{ action: "mail.send", match: { input: { recipient: "ana" } }, response: { responseNumber: 2, status: 202, body: { ok: true } } }] }));
      const commands: string[][] = [];
      let callReads = 0;
      const exact = { run: async (args: string[], input?: string) => {
        commands.push(args);
        if (args[1] === "calls") return JSON.stringify({ calls: callReads++ === 0 ? [{ callId: "c3", action: "mail.send", input: { recipient: "ana", subject: "Hi" }, responseNumber: 2, awaitingAt: 8 }] : [{ callId: "c3", action: "mail.send", input: { recipient: "ana", subject: "Hi" }, responseNumber: 3, attempts: 2, nextAttemptAt: 100 }] });
        expect(JSON.parse(input!)).toEqual({ responseNumber: 2, status: 202, body: { ok: true } });
        return JSON.stringify({ accepted: true, attempt: 1 });
      } };
      const applied = await runScenario(exact, filename);
      expect(applied.applied).toHaveLength(1);
      expect(applied.pending).toEqual([{ callId: "c3", action: "mail.send", input: { recipient: "ana", subject: "Hi" }, responseNumber: 3, attempts: 2, nextAttemptAt: 100 }]);
      expect(commands).toEqual([["test", "calls"], ["test", "reply", "c3"], ["test", "calls"]]);
      await writeFile(filename, JSON.stringify({ version: 1, responses: [{ action: "mail.send", match: { input: { recipient: "ana" } }, response: { responseNumber: 1, status: 202, body: { ok: true } } }] }));
      const mismatch = { run: async () => JSON.stringify({ calls: [{ callId: "c3", action: "mail.send", input: { recipient: "ana" }, responseNumber: 3, awaitingAt: 10 }] }) };
      await expect(runScenario(mismatch, filename)).rejects.toThrow("expected response 3, got 1");
      await writeFile(filename, JSON.stringify({ version: 1, responses: [{ action: "mail.send", match: {}, response: { responseNumber: 2, status: 200, body: {}, extra: true } }] }));
      await expect(runScenario(exact, filename)).rejects.toThrow("unknown field");
      await writeFile(filename, "[]");
      await expect(runScenario(exact, filename)).rejects.toThrow("Scenario must be a JSON object");
      await writeFile(filename, " ".repeat(1024 * 1024 + 1));
      await expect(runScenario(exact, filename)).rejects.toThrow("regular file no larger than");
      const root = path.join(directory, "project"); const tests = path.join(root, "tests"); const outside = path.join(directory, "outside.json");
      await mkdir(tests, { recursive: true }); await writeFile(outside, "{}");
      const escaped = path.join(tests, "escape.json"); await symlink(outside, escaped);
      await expect(resolveScenarioPath(root, escaped)).rejects.toThrow("inside project tests/");
      await writeFile(path.join(tests, "okay.json"), "{}");
      expect(await resolveScenarioPath(root, path.join(tests, "okay.json"))).toBe(await realpath(path.join(tests, "okay.json")));
      const oversized = path.join(directory, "reply.json"); await writeFile(oversized, " ".repeat(64 * 1024 + 1));
      await expect(readReplyFile(oversized)).rejects.toThrow("regular file no larger than");
      await expect(readReplyInput(new Blob([" ".repeat(64 * 1024 + 1)]).stream())).rejects.toThrow("Reply JSON exceeds");
      await writeFile(filename, JSON.stringify({ version: 1, responses: [
        { action: "mail.send", match: { input: { recipient: "one" } }, response: { responseNumber: 1, status: 200, body: {} } },
        { action: "mail.send", match: { input: { recipient: "two" } }, response: { responseNumber: 99, status: 200, body: {} } }] }));
      let reads = 0;
      const partial = { run: async (args: string[], input?: string) => {
        if (args[1] === "calls") return JSON.stringify({ calls: reads++ === 0 ? [
          { callId: "first", action: "mail.send", input: { recipient: "one" }, responseNumber: 1, awaitingAt: 1 },
          { callId: "second", action: "mail.send", input: { recipient: "two" }, responseNumber: 2, awaitingAt: 2 },
        ] : [{ callId: "second", action: "mail.send", input: { recipient: "two" }, responseNumber: 2, awaitingAt: 2 }] });
        if (args[1] === "reply") return JSON.stringify({ accepted: true });
        throw Error("Unexpected command");
      } };
      let refusal: ScenarioRefusal | undefined;
      try { await runScenario(partial, filename); } catch (error) { if (error instanceof ScenarioRefusal) refusal = error; else throw error; }
      expect(refusal?.result).toMatchObject({ refused: true, applied: [{ callId: "first" }], pending: [{ callId: "second" }] });
      await writeFile(filename, JSON.stringify({ version: 1, responses: [{ action: "mail.send", match: {}, response: { responseNumber: 1, error: "timeout" } }] }));
      const rejectedReply = { run: async (args: string[]) => args[1] === "calls"
        ? JSON.stringify({ calls: [{ callId: "stale", action: "mail.send", responseNumber: 1, awaitingAt: 1 }] })
        : JSON.stringify({ accepted: false, reason: "stale" }) };
      let rejected: ScenarioRefusal | undefined;
      try { await runScenario(rejectedReply, filename); } catch (error) { if (error instanceof ScenarioRefusal) rejected = error; else throw error; }
      expect(rejected?.result).toMatchObject({ refused: true, applied: [], pending: [{ callId: "stale" }] });
    } finally { await rm(directory, { recursive: true, force: true }); }
  });

  test("events controls authorize local reads and mutations with the owner token", async () => {
    const mailbox = path.join(directory, "control-mailbox.jsonl"); await writeFile(mailbox, "");
    const mutations: string[] = [];
    const controls = {
      status: async () => ({ mode: "test", pausedSchedules: [{ action: "digest.run", paused: true }] }),
      calls: async () => ({ calls: [] }),
      reply: async (id: string, body: string) => { mutations.push(`reply:${id}:${body}`); return { accepted: false }; },
      schedule: async (action: string) => { mutations.push(`schedule:${action}`); return { ok: true }; },
    };
    const feed = serveEvents(async () => ({ summary: { usage: { days: [] }, metrics: [], actions: [] }, calls: [], notices: [], signals: [] }) as unknown as Sources, "dep_1", mailbox, 0, controls);
    try {
      const base = new URL(feed.url); const token = new URLSearchParams(base.hash.slice(1)).get("control")!; base.hash = "";
      const get = (route: string, headers: Record<string, string> = {}) => fetch(new URL(route, base), { headers: { "X-Konae-Control": token, ...headers } });
      expect((await get("test/status")).status).toBe(200);
      expect((await get("test/calls", { Origin: "http://localhost:4173" })).status).toBe(403);
      expect((await get("events.json", { Origin: "http://localhost:4173" })).status).toBe(403);
      expect((await fetch(new URL("test/status", base))).status).toBe(403);
      const reply = await fetch(new URL("test/reply/c-1", base), { method: "POST", headers: { "X-Konae-Control": token, Origin: feed.origin, "content-type": "application/json" }, body: '{"responseNumber":1}' });
      expect(await reply.json()).toEqual({ accepted: false });
      const schedule = await fetch(new URL("test/schedule/digest.run", base), { method: "POST", headers: { "X-Konae-Control": token, Origin: feed.origin, "content-type": "application/json" }, body: "{}" });
      expect(await schedule.json()).toEqual({ ok: true });
      const oversized = await fetch(new URL("test/reply/c-2", base), { method: "POST", headers: { "X-Konae-Control": token, Origin: feed.origin, "content-type": "application/json" }, body: " ".repeat(65537) });
      expect(oversized.status).toBe(413);
      const invalidSchedule = await fetch(new URL("test/schedule/digest.run", base), { method: "POST", headers: { "X-Konae-Control": token, Origin: feed.origin, "content-type": "application/json" }, body: "[]" });
      expect(invalidSchedule.status).toBe(400);
      expect(mutations).toEqual(["reply:c-1:{\"responseNumber\":1}", "schedule:digest.run"]);
    } finally { feed.stop(); }
  });

  test("kernelEvents lists the same events from a record as from the four owner tools", async () => {
    const notice = (noticeId: string, state: "delivered" | "failed") => ({ noticeId, action: "orders.create", state, attempts: 1, errorKind: state === "failed" ? "rejected" : null, createdAt: 10, updatedAt: 11, nextAttemptAt: null });
    const record = {
      summary: { usage: { days: [], scheduled: [{ action: "digest.send", at: 20, outcome: "ok", changes: 2 }] }, metrics: [], actions: [] },
      calls: [{ callId: "c1", action: "orders.ship", state: "failed", attempts: 3, method: "POST", url: "https://api.example.test/ship", status: 500, error: "Server error", answer: null, createdAt: 30, updatedAt: 31, nextAttemptAt: null, then: null }],
      notices: [notice("n1", "delivered"), notice("n2", "failed")],
      signals: [{ name: "order.placed", at: 40, properties: { total: 3 } }] } as unknown as Sources;
    const asked: Array<{ name: string; input: Record<string, unknown> }> = [];
    const client = { async call<T>(name: string, input: Record<string, unknown>): Promise<T> {
      asked.push({ name, input });
      return ({ usage_summary: record.summary, calls_read: { calls: record.calls }, notices_read: { notices: record.notices }, signals_read: { signals: record.signals } } as Record<string, unknown>)[name] as T;
    } };
    const ranges: Array<{ from: string; to: string }> = [];
    const fromRecord: ReadRecord = async (range) => { ranges.push(range); return record; };

    for (const mailboxShowsDelivered of [false, true]) {
      const events = await kernelEvents(fromRecord, 3, mailboxShowsDelivered);
      expect(await kernelEvents(deploymentRecord(client, "dep_1"), 3, mailboxShowsDelivered)).toEqual(events);
      expect(events.map((event) => event.id)).toEqual(["signal:40:order.placed:0", "call:c1", "scheduled:20:digest.send:0", ...(mailboxShowsDelivered ? [] : ["notice:n1"]), "notice:n2"]);
    }
    expect(ranges).toEqual([usageRange(3), usageRange(3)]);
    expect(asked.slice(0, 4)).toEqual([
      { name: "usage_summary", input: { projectId: "dep_1", ...usageRange(3) } },
      { name: "calls_read", input: { projectId: "dep_1" } },
      { name: "notices_read", input: { projectId: "dep_1" } }, { name: "signals_read", input: { projectId: "dep_1" } }]);
    const runs: string[][] = [];
    expect(await kernelRecord({ async run(args) { runs.push(args); return JSON.stringify(record); } })(usageRange(3))).toEqual(record);
    expect(runs).toEqual([["events", "--from", usageRange(3).from, "--to", usageRange(3).to]]);
  });

  test("tool calls one owner tool with its JSON arguments and prints the answer", async () => {
    answers.project_inspect = { deployment: { id: "dep_1" } };
    const run = cli("tool", "project_inspect", '{"projectId":"app_test"}', "--dir", directory, "--url", origin());
    expect(await run.exited).toBe(0);
    expect(await new Response(run.stdout).text()).toBe(`${JSON.stringify({ deployment: { id: "dep_1" } }, null, 2)}\n`);
    expect(calls).toEqual([{ name: "project_inspect", arguments: { projectId: "app_test" } }]);

    expect(await cli("tool", "--url", origin(), "session_inspect").exited).toBe(0);
    expect(calls.at(-1)).toEqual({ name: "session_inspect", arguments: {} });

    failing.add("secret_set");
    const refused = cli("tool", "secret_set", '{"projectId":"app_test","name":"hook","value":"v"}', "--url", origin());
    expect(await refused.exited).toBe(1);
    expect(await new Response(refused.stderr).text()).toBe("secret_set failed\n");

    const unnamed = cli("tool", "--url", origin());
    expect(await unnamed.exited).toBe(1);
    expect(await new Response(unnamed.stderr).text()).toContain("Name the tool");
    expect(HELP).toContain("set <name> --dir <folder> [--use route|call|google]");
  });

  test("tool --stdin reads one argument from standard input, so a secret stays off the command line", async () => {
    const piped = Bun.spawn([process.execPath, "run", path.join(import.meta.dir, "konae.ts"), "tool", "secret_set", '{"projectId":"app_test","name":"hook"}', "--stdin", "value", "--url", origin()], {
      env: {...process.env, KONAE_MCP_TOKEN: "token" }, stdin: new Blob(["whsec_piped\n"]), stdout: "pipe", stderr: "pipe" });
    expect(await piped.exited).toBe(0);
    expect(calls).toEqual([{ name: "secret_set", arguments: { projectId: "app_test", name: "hook", value: "whsec_piped" } }]);
  });

  test("tool and domain talk to --url or the installation login saved, as publish does", async () => {
    for (const run of [cli("tool", "session_inspect", "--dir", directory), cli("domain", "--deployment", "dep_1", "--dir", directory)]) {
      expect(await run.exited).toBe(1);
      expect(await new Response(run.stderr).text()).toBe(`${NO_INSTALLATION}\n`);
    }
    expect(calls).toEqual([]);
    await mkdir(path.join(directory, ".konae"));
    await writeFile(path.join(directory, ".konae/credentials.json"), JSON.stringify({ url: origin(), token: "saved" }));
    expect(await cli("tool", "session_inspect", "--dir", directory).exited).toBe(0);
    expect(calls).toEqual([{ name: "session_inspect", arguments: {} }]);
  });

  test("remote commands bind the saved credential to its installation", async () => {
    let received = 0;
    const separate = Bun.serve({ port: 0, hostname: "127.0.0.1", fetch() {
      received++;
      return new Response(null, { status: 500 });
    } });
    try {
      const { KONAE_MCP_TOKEN: _discard, ...withoutExplicitToken } = process.env;
      const runAt = (url: string, env: typeof process.env) => Bun.spawn([
        process.execPath, "run", path.join(import.meta.dir, "konae.ts"), "tool", "session_inspect", "--dir", directory, "--url", url,
      ], { env, stdout: "pipe", stderr: "pipe" });
      await mkdir(path.join(directory, ".konae"));
      const file = path.join(directory, ".konae/credentials.json");
      await writeFile(file, JSON.stringify({ url: origin(), token: "saved-fixture" }));

      const refused = runAt(`http://127.0.0.1:${separate.port}`, withoutExplicitToken);
      expect(await refused.exited).toBe(1);
      expect(await new Response(refused.stderr).text()).toContain("No saved credential for this installation.");
      expect(received).toBe(0);

      expect(await runAt(origin() + "/editor", withoutExplicitToken).exited).toBe(0);
      await writeFile(file, JSON.stringify({ url: `http://127.0.0.1:${separate.port}`, token: "saved-fixture" }));
      expect(await runAt(origin(), { ...withoutExplicitToken, KONAE_MCP_TOKEN: "explicit-fixture" }).exited).toBe(0);
      expect(calls.map(({ name }) => name)).toEqual(["session_inspect", "session_inspect"]);
      expect(received).toBe(0);
    } finally { separate.stop(true); }
  });

  test("tool takes one JSON object as its arguments", () => {
    expect(toolArguments()).toEqual({});
    expect(toolArguments('{"projectId":"dep_1"}')).toEqual({ projectId: "dep_1" });
    expect(toolArguments('{"projectId":"app_1","name":"hook"}', { key: "value", value: "whsec_1\r\n" })).toEqual({ projectId: "app_1", name: "hook", value: "whsec_1" });
    expect(toolArguments(undefined, { key: "value", value: "v" })).toEqual({ value: "v" });
    for (const text of ["[1]", "null", "3", "{deploymentId}"]) expect(() => toolArguments(text)).toThrow(`The arguments must be one JSON object, such as '{"projectId":"app_1"}', not ${text}.`);
  });

  test("ignoreInGit adds an entry once", async () => {
    const file = path.join(directory, ".gitignore");
    await writeFile(file, "node_modules\n.konae/");
    await ignoreInGit(directory, [".konae/", "node_modules/", "dist/"]);
    await ignoreInGit(directory, [".konae/", "dist/"]);
    expect(await readFile(file, "utf8")).toBe("node_modules\n.konae/\ndist/\n");
  });
});
