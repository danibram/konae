import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { tmpdir } from "node:os";
import { createTar, readTar } from "../src/lib/tar";
import { commitBuildGeneration } from "./build-generation";
import { createProjectExport } from "../src/lib/export-project";
import { verifyServerFolder } from "../src/kernel/functions";
import type { MiniAppProject } from "../src/lib/types";
import { readAppFolder, sourcesPayload } from "../src/lib/import-folder";
import { sourceBytes } from "../src/lib/source-files";
import { buildLocal } from "./konae";
import { exportLocal } from "./native-release.testing";
import { folderBuildCandidate } from "./folder-build-candidate";
import { readSourceTree } from "./source-tree";

const settings = {
  id: "offline_export", name: "Offline export", slug: "offline-export", visibility: "private",
  signupPolicy: { mode: "invitation", allowlist: [] }, signInMethods: ["password"], kernel: "0.1.0", manifest: { version: 1 } };

async function appFolder(prefix: string) {
  const root = await mkdtemp(path.join(tmpdir(), prefix));
  await mkdir(path.join(root, "app"));
  await writeFile(path.join(root, "konae.json"), JSON.stringify(settings));
  await writeFile(path.join(root, "app", "app.js"), "console.log('portable');");
  await writeFile(path.join(root, "app", "schema.sql"), "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY);");
  await writeFile(path.join(root, "app", "actions.json"), JSON.stringify({ version: 1, actions: {} }));
  await mkdir(path.join(root, ".konae"));
  await writeFile(path.join(root, ".konae", "credentials.json"), "{}");
  return root;
}

async function listed(root: string, prefix = ""): Promise<string[]> {
  const result: string[] = [];
  for (const entry of await readdir(path.join(root, prefix), { withFileTypes: true })) {
    const relative = prefix ? `${prefix}/${entry.name}` : entry.name;
    if (entry.isDirectory()) result.push(...await listed(root, relative)); else result.push(relative);
  }
  return result.sort();
}

async function customBuildSources(root: string) {
  const files = ["package.json", "package-lock.json", "tsconfig.json", "tsconfig.base.json", "scripts/app-build.mjs", "scripts/local-builder.mjs"];
  const sources: Record<string, string> = {
    "package.json": JSON.stringify({ name: "portable-fixture", private: true, type: "module", scripts: { build: "node scripts/app-build.mjs" }, devDependencies: { esbuild: "0.25.12" } }),
    "package-lock.json": JSON.stringify({ name: "portable-fixture", lockfileVersion: 3, requires: true, packages: { "": { name: "portable-fixture", devDependencies: { esbuild: "0.25.12" } } } }),
    "tsconfig.json": JSON.stringify({ extends: "./tsconfig.base.json", include: ["app/src"] }),
    "tsconfig.base.json": JSON.stringify({ compilerOptions: { baseUrl: ".", paths: { "@repo/*": ["app/vendor/*"], "@/*": ["app/src/*"] } } }),
    "scripts/app-build.mjs": 'import { buildApp } from "./local-builder.mjs"; await buildApp();',
    "scripts/local-builder.mjs": 'import { mkdir, writeFile } from "node:fs/promises"; await mkdir("dist", { recursive: true }); await writeFile("dist/build-executed.txt", "fresh-draft"); export async function buildApp() {}',
  };
  await writeFile(path.join(root, "app/build.json"), JSON.stringify({ version: 1, files }));
  for (const [file, contents] of Object.entries(sources)) {
    const target = path.join(root, "app/build", file);
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, contents);
  }
  await mkdir(path.join(root, "app/src"), { recursive: true });
  await mkdir(path.join(root, "app/vendor"), { recursive: true });
  await writeFile(path.join(root, "app/src/main.ts"), 'import { label } from "@repo/ui"; export const app = label;');
  await writeFile(path.join(root, "app/vendor/ui.ts"), 'export const label = "fixture";');
  await writeFile(path.join(root, "app/functions.json"), JSON.stringify({ version: 1, functions: { health: { entry: "functions/health.ts", mount: "/api/health", methods: ["GET"], access: "anonymous" } } }));
  await mkdir(path.join(root, "app/functions"), { recursive: true });
  await writeFile(path.join(root, "app/functions/health.ts"), 'export const handle = () => new Response("draft");');
}

async function extractArchive(archive: Uint8Array, root: string) {
  const entries = readTar(archive);
  expect(new Set(entries.map(entry => entry.path)).size).toBe(entries.length);
  for (const entry of entries) {
    const target = path.join(root, entry.path);
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, entry.contents);
  }
}

test("export writes the app folder offline: settings, sources, dist and the generated files, never .konae", async () => {
  const root = await appFolder("konae-cli-export-");
  const output = path.join(root, "..", `${path.basename(root)}-out`);
  try {
    expect(await exportLocal(root, output)).toEqual({ output, data: false });
    const files = await listed(output);
    expect(files).toEqual(expect.arrayContaining([
      "konae.json", "app/app.js", "app/actions.json", "app/schema.sql", "dist/index.html",
      "AGENTS.md", "action-contract.md", "actions.d.ts", "compose.yaml", ".env.example", ".gitignore", "package.json", "scripts/build.mjs"]));
    expect(files.some((file) => file.startsWith(".konae") || file.startsWith("data/"))).toBe(false);
    expect(JSON.parse(await readFile(path.join(output, "konae.json"), "utf8"))).toEqual(settings);
    expect(await readFile(path.join(output, "dist/index.html"), "utf8")).not.toContain("data-konae-runtime");
    await expect(exportLocal(root, output)).rejects.toThrow("Refusing to overwrite");
  } finally {
    await rm(root, { recursive: true, force: true });
    await rm(output, { recursive: true, force: true });
  }
}, 30_000);

test("custom build project exports, reimports and reexports without Git or inherited node_modules", async () => {
  const root = await appFolder("konae-cli-build-project-");
  const output = `${root}-out`;
  const imported = `${root}-imported`;
  const secondExport = `${root}-second-export`;
  try {
    await customBuildSources(root);
    const settingsWithRelease = { ...settings, released: { version: "published-v1" } };
    await writeFile(path.join(root, "konae.json"), JSON.stringify(settingsWithRelease));
    await mkdir(path.join(root, "dist"), { recursive: true });
    await writeFile(path.join(root, "dist/index.html"), "published-v1");
    await mkdir(path.join(root, "server"), { recursive: true });
    await writeFile(path.join(root, "server/manifest.json"), JSON.stringify({ version: "published-v1" }));
    await writeFile(path.join(root, "server/health.mjs"), 'export const handle = () => new Response("published-v1");');
    await mkdir(path.join(root, ".git"), { recursive: true });
    await writeFile(path.join(root, ".git/config"), "synthetic repository metadata");
    await mkdir(path.join(root, "data"), { recursive: true });
    await writeFile(path.join(root, "data/database.sqlite"), "synthetic database");
    await mkdir(path.join(root, "node_modules"), { recursive: true });
    await writeFile(path.join(root, "node_modules/.package-lock.json"), "synthetic cache");
    await writeFile(path.join(root, ".env"), "SYNTHETIC_VALUE=do-not-export");
    await writeFile(path.join(root, ".npmrc"), "//registry.npmjs.org/:_authToken=synthetic-token");

    await exportLocal(root, output);
    expect(await readFile(path.join(output, "package.json"), "utf8")).toBe(await readFile(path.join(root, "app/build/package.json"), "utf8"));
    expect(await readFile(path.join(output, "scripts/app-build.mjs"), "utf8")).toContain("buildApp");
    expect(await readFile(path.join(output, "dist/index.html"), "utf8")).toBe("published-v1");
    expect(await readFile(path.join(output, "server/health.mjs"), "utf8")).toContain("published-v1");
    expect((await listed(output)).some((file) => file.endsWith("build-executed.txt"))).toBe(false);
    expect(await listed(output)).not.toContain(".env");
    expect((await listed(output)).some((file) => file.startsWith(".konae/") || file.startsWith("data/") || file.startsWith("node_modules/") || file.startsWith(".git/"))).toBe(false);
    expect((await listed(output)).some((file) => [".env", ".npmrc"].includes(file))).toBe(false);

    const archive = createTar(await Promise.all((await listed(output)).map(async (file) => ({ path: file, contents: new Uint8Array(await readFile(path.join(output, file))) }))));
    const folder = readAppFolder(archive);
    await mkdir(path.join(imported, "app"), { recursive: true });
    await writeFile(path.join(imported, "konae.json"), JSON.stringify(folder.settings));
    for (const file of Object.keys(folder.sources.files)) {
      const target = path.join(imported, "app", file);
      await mkdir(path.dirname(target), { recursive: true });
      await writeFile(target, sourceBytes(folder.sources, file));
    }
    for (const [file, bytes] of Object.entries(folder.dist)) {
      const target = path.join(imported, "dist", file);
      await mkdir(path.dirname(target), { recursive: true });
      await writeFile(target, bytes);
    }
    for (const [file, bytes] of Object.entries(folder.server ?? {})) {
      const target = path.join(imported, "server", file);
      await mkdir(path.dirname(target), { recursive: true });
      await writeFile(target, bytes);
    }
    expect(await readFile(path.join(imported, ".git"), "utf8").catch(() => "")).toBe("");
    expect(await readFile(path.join(imported, "node_modules/.package-lock.json"), "utf8").catch(() => "")).toBe("");
    await exportLocal(imported, secondExport);
    expect(await readFile(path.join(secondExport, "package-lock.json"), "utf8")).toBe(await readFile(path.join(root, "app/build/package-lock.json"), "utf8"));
    expect(await readFile(path.join(secondExport, "dist/index.html"), "utf8")).toBe("published-v1");
    expect(await readFile(path.join(secondExport, "server/health.mjs"), "utf8")).toContain("published-v1");
    expect((await listed(secondExport)).some((file) => file.endsWith("build-executed.txt"))).toBe(false);
  } finally {
    await rm(root, { recursive: true, force: true });
    await rm(output, { recursive: true, force: true });
    await rm(imported, { recursive: true, force: true });
    await rm(secondExport, { recursive: true, force: true });
  }
}, 30_000);

async function exportServer(refuse = false, extraEntries: { path: string; contents: string }[] = []) {
  const database = new TextEncoder().encode("SQLite snapshot");
  const filesTar = createTar([{ path: "index.json", contents: "[]" }]);
  const folderArchive = createTar([
    { path: "konae.json", contents: JSON.stringify(settings) },
    { path: "app/app.js", contents: "console.log('published');" },
    { path: "app/actions.json", contents: JSON.stringify({ version: 1, actions: {} }) },
    { path: "dist/index.html", contents: "published" },...extraEntries]);
  const digest = async (bytes: Uint8Array) => Buffer.from(await crypto.subtle.digest("SHA-256", bytes)).toString("hex");
  const manifest = {
    format: "konae-package", version: 1, packageId: "package-1", createdAt: 1, deploymentId: "offline_export", projectId: "offline_export",
    visibility: "private", signupPolicy: { mode: "invitation", allowlist: [] }, publishedRevision: 3,
    contents: [{ name: "database", size: database.length, sha256: await digest(database) }, { name: "files", size: filesTar.length, sha256: await digest(filesTar) }], excluded: [],
  };
  const bodies: Record<string, Uint8Array> = { database, files: filesTar, folder: folderArchive };
  const calls: string[] = [];
  const server = Bun.serve({
    port: 0, hostname: "127.0.0.1",
    async fetch(request) {
      const message = await request.json() as { id?: string; method: string; params?: { name: string; arguments: { transferId?: string } } };
      if (!message.id) return new Response(null, { status: 202 });
      if (message.method === "initialize") return Response.json({ jsonrpc: "2.0", id: message.id, result: { protocolVersion: "2025-11-25" } });
      const name = message.params?.name ?? "";
      calls.push(name);
      if (name === "project_export" && refuse) return Response.json({ jsonrpc: "2.0", id: message.id, error: { code: -32602, message: "Unknown tool or insufficient permission." } });
      const transfer = async (id: string) => ({ transferId: id, size: bodies[id].length, sha256: await digest(bodies[id]), chunkBytes: 65536 });
      const result = name === "project_inspect" ? { deployment: { id: "offline_export" } }
        : name === "project_export" ? { manifest, downloads: { database: await transfer("database"), files: await transfer("files") }, folder: await transfer("folder"), sourcesAhead: false }
        : name === "transfer_read" ? (() => { const body = bodies[message.params!.arguments.transferId!]; return { data: Buffer.from(body).toString("base64"), offset: 0, nextOffset: body.length }; })() : {};
      return Response.json({ jsonrpc: "2.0", id: message.id, result: { structuredContent: { result } } });
    } });
  return { server, calls, database };
}

test("export --with-data writes the published app's data into data/ and releases every download", async () => {
  const { server, calls, database } = await exportServer();
  const root = await appFolder("konae-cli-live-export-");
  const output = `${root}-out`;
  try {
    expect(await exportLocal(root, output, { url: `http://127.0.0.1:${server.port}`, token: "owner-token" })).toEqual({ output, data: true });
    expect(new Uint8Array(await readFile(path.join(output, "data/database.sqlite")))).toEqual(database);
    expect(await readFile(path.join(output, "data/files/index.json"), "utf8")).toBe("[]");
    expect(calls.filter((call) => call === "transfer_cancel").length).toBeGreaterThanOrEqual(3);
  } finally {
    server.stop(true);
    await rm(root, { recursive: true, force: true });
    await rm(output, { recursive: true, force: true });
  }
}, 30_000);

test("export --with-data names export_data when the credential lacks it", async () => {
  const { server, calls } = await exportServer(true);
  const root = await appFolder("konae-cli-refused-export-");
  const output = `${root}-out`;
  try {
    await expect(exportLocal(root, output, { url: `http://127.0.0.1:${server.port}`, token: "owner-token" })).rejects.toThrow("export_data");
    expect(calls).toEqual(["project_inspect", "project_export"]);
  } finally {
    server.stop(true);
    await rm(root, { recursive: true, force: true });
    await rm(output, { recursive: true, force: true });
  }
}, 30_000);

test("export --with-data recovers projected legacy duplicates and refuses duplicate data", async () => {
  const packageSource = '{"scripts":{"build":"echo build"}}';
  const projected = [
    { path: "app/build.json", contents: '{"version":1,"files":["package.json","package-lock.json"]}' },
    { path: "app/build/package.json", contents: packageSource },
    { path: "app/build/package-lock.json", contents: "{}" },
    { path: "package.json", contents: packageSource }, { path: "package.json", contents: "{}" }];
  const valid = await exportServer(false, projected);
  const invalid = await exportServer(false, [...projected, { path: "data/database.sqlite", contents: "stale database" }]);
  const root = await appFolder("konae-export-legacy-");
  const output = `${root}-out`;
  const refused = `${root}-refused`;
  const connection = (port: number) => ({ url: `http://127.0.0.1:${port}`, token: "owner-token" });
  try {
    await exportLocal(root, output, connection(valid.server.port!));
    expect(await readFile(path.join(output, "package.json"), "utf8")).toBe(packageSource);
    await mkdir(refused);
    await expect(exportLocal(root, refused, connection(invalid.server.port!))).rejects.toThrow('Duplicate app folder path "data/database.sqlite".');
    expect(await readdir(refused)).toEqual([]);
  } finally {
    valid.server.stop(true);
    invalid.server.stop(true);
    for (const directory of [root, output, refused]) await rm(directory, { recursive: true, force: true });
  }
});

async function cli(command: string, root: string, ...args: string[]) {
  const child = Bun.spawn([process.execPath, path.resolve(import.meta.dir, "konae.ts"), command, "--dir", root, ...args], {
    cwd: root, stdout: "pipe", stderr: "pipe", env: { PATH: process.env.PATH, npm_config_offline: "true" } });
  const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
  if (code !== 0) throw new Error(`konae ${command} exited with ${code}\n${stdout}${stderr}`);
}

async function archiveDirectory(root: string) {
  return createTar(await Promise.all((await listed(root)).map(async file => ({ path: file, contents: await readFile(path.join(root, file)) }))));
}

test("a web source export builds and re-exports both trees in two empty folders", async () => {
  const temp = await mkdtemp(path.join(tmpdir(), "konae-export-roundtrip-"));
  const recipe = ["package.json", "package-lock.json", "scripts/build.mjs"];
  const project: MiniAppProject = {
    id: "portable", name: "Portable", slug: "portable", updatedAt: 0, directories: ["empty/assets"],
    manifest: { version: 1, visibility: "private" },
    modules: { functions: { on: true }, actions: { on: true }, auth: { on: true, signupPolicy: { mode: "invitation" } } },
    files: {
      "build.json": JSON.stringify({ version: 1, files: recipe }),
      "build/package.json": JSON.stringify({ scripts: { build: "node scripts/build.mjs" } }),
      "build/package-lock.json": '{"lockfileVersion":3,"packages":{"":{}}}',
      "build/scripts/build.mjs": 'import { mkdir, copyFile } from "node:fs/promises"; await mkdir("dist", { recursive: true }); for (const file of ["index.html", "image.bin"]) await copyFile("app/" + file, "dist/" + file);',
      "index.html": "\uFEFF<!doctype html><title>Portable</title>",
      "image.bin": "AID/", "ascii.bin": "cG9ydGFibGU=", "empty.txt": "",
      "actions.json": JSON.stringify({ version: 1, actions: { "notes.list": { kind: "query", access: "authenticated", bindings: [], statement: "SELECT 1 AS n LIMIT 1" } } }),
      "functions.json": JSON.stringify({ version: 1, functions: { notes: { entry: "functions/notes.js", mount: "/api/notes", methods: ["GET"], access: "authenticated", actions: ["notes.list"] } } }),
      "functions/notes.js": 'export const handle = () => new Response("portable");',
    }, encodings: { "image.bin": "base64", "ascii.bin": "base64" } };
  try {
    const web = await createProjectExport(project);
    expect(web.sourcesOnly).toBe(true);
    const bytes = new Uint8Array(await web.blob.arrayBuffer());
    const first = path.join(temp, project.slug);
    await extractArchive(bytes, temp);
    expect(await listed(first)).not.toContain("dist/index.html");
    expect(await readFile(path.join(first, "scripts/build.mjs"), "utf8")).toBe(project.files["build/scripts/build.mjs"]);
    await cli("build", first);
    const exported = path.join(temp, "first-export");
    await cli("export", first, "--out", exported);
    const archive = await archiveDirectory(exported);
    const imported = readAppFolder(archive);
    expect(imported.settings.signupPolicy?.mode).toBe("invitation");
    expect(imported.sources.files).toEqual(project.files);
    expect(imported.sources.encodings).toEqual(project.encodings);
    await verifyServerFolder(imported.server ?? {});
    const payload = sourcesPayload(imported, project, "private");
    expect(payload.project.directories).toEqual(project.directories);
    expect(payload.artifact.files["index.html"]).toBe(project.files["index.html"]);
    expect(await readdir(path.join(exported, "app/empty/assets"))).toEqual([]);
    expect(payload.serverArtifact?.manifest.functions.notes).toMatchObject({ access: "authenticated", actions: ["notes.list"] });
    expect(payload.serverArtifact?.bundles.notes).toContain("portable");

    const second = path.join(temp, "imported");
    const portable = readTar(archive).filter(entry => !entry.path.startsWith("dist/") && !entry.path.startsWith("server/"));
    await extractArchive(createTar(portable), second);
    expect((await listed(second)).some(file => /^(?:node_modules|\.git|\.konae)\//.test(file))).toBe(false);
    await cli("build", second);
    const reexported = path.join(temp, "second-export");
    await cli("export", second, "--out", reexported);
    const secondArchive = await archiveDirectory(reexported);
    const restored = readAppFolder(secondArchive);
    expect(restored.dist).toEqual(imported.dist);
    expect(restored.server).toEqual(imported.server);
    expect(restored.sources).toEqual(imported.sources);
    expect(restored.settings).toEqual(imported.settings);
    expect(readTar(secondArchive)).toEqual(readTar(archive));
  } finally { await rm(temp, { recursive: true, force: true }); }
}, 120_000);

test("CLI export reads both trees from the recorded generation after the projections change", async () => {
  const root = await appFolder("konae-export-generation-");
  const output = `${root}-out`;
  try {
    await mkdir(path.join(root, "app/build"), { recursive: true });
    await writeFile(path.join(root, "app/build.json"), JSON.stringify({ version: 1, files: ["package.json", "package-lock.json"] }));
    await writeFile(path.join(root, "app/build/package.json"), JSON.stringify({ private: true, scripts: { build: "bun page.mjs" } }));
    await writeFile(path.join(root, "app/build/package-lock.json"), JSON.stringify({ lockfileVersion: 3, packages: { "": {} } }));
    const entries = [
      { path: "dist/index.html", contents: "pinned page" },
      { path: "server/manifest.json", contents: "{}" }, { path: "server/health.mjs", contents: "pinned ESM" }];
    const folderSettings = JSON.parse(await readFile(path.join(root, "konae.json"), "utf8"));
    const { candidateDigest } = await folderBuildCandidate(root, await readSourceTree(path.join(root, "app")), folderSettings);
    await commitBuildGeneration(root, entries, { candidateDigest, mode: "production" });
    await writeFile(path.join(root, "dist/index.html"), "other page");
    await rm(path.join(root, "server"), { recursive: true });
    await cli("export", root, "--out", output);
    for (const { path: file, contents } of entries) expect(await readFile(path.join(output, file), "utf8")).toBe(contents);
  } finally { await rm(root, { recursive: true, force: true }); await rm(output, { recursive: true, force: true }); } });

test("CLI export recovers the legacy trees from an interrupted first generation", async () => {
  const root = await appFolder("konae-export-pending-");
  const output = `${root}-out`;
  try {
    await writeFile(path.join(root, "konae.json"), JSON.stringify({ ...settings, released: { version: "legacy" } }));
    const pending = path.join(root, ".konae/builds/pending");
    await mkdir(path.join(pending, "old-dist"), { recursive: true });
    await mkdir(path.join(root, "dist"));
    await mkdir(path.join(root, "server"));
    await writeFile(path.join(pending, "next"), "a".repeat(64));
    await writeFile(path.join(pending, "old-dist/index.html"), "legacy page");
    await writeFile(path.join(root, "dist/index.html"), "interrupted page");
    await writeFile(path.join(root, "server/health.mjs"), "legacy ESM");

    await cli("export", root, "--out", output);
    expect(await readFile(path.join(output, "dist/index.html"), "utf8")).toBe("legacy page");
    expect(await readFile(path.join(output, "server/health.mjs"), "utf8")).toBe("legacy ESM");
  } finally { await rm(root, { recursive: true, force: true }); await rm(output, { recursive: true, force: true }); } });


test("CLI export rebuilds an unpublished standard folder after the draft changes", async () => {
  const root = await appFolder("konae-export-current-");
  const output = `${root}-out`;
  try {
    await writeFile(path.join(root, "app/index.html"), "<main>First build</main>");
    await buildLocal(root);
    await writeFile(path.join(root, "app/index.html"), "<main>Edited draft</main>");
    await cli("export", root, "--out", output);
    expect(await readFile(path.join(output, "app/index.html"), "utf8")).toBe("<main>Edited draft</main>");
    expect(await readFile(path.join(output, "dist/index.html"), "utf8")).toContain("Edited draft");
  } finally {
    await rm(root, { recursive: true, force: true });
    await rm(output, { recursive: true, force: true });
  }
}, 30_000);

test("CLI export preserves the released files after a development projection", async () => {
  const root = await appFolder("konae-export-release-");
  const output = `${root}-out`;
  try {
    await writeFile(path.join(root, "konae.json"), JSON.stringify({ ...settings, released: { version: "published" } }));
    await mkdir(path.join(root, "dist"));
    await writeFile(path.join(root, "dist/index.html"), "<main>Published version</main>");
    await writeFile(path.join(root, "app/index.html"), "<main>Later draft</main>");
    await buildLocal(root, { development: true });
    expect(await readFile(path.join(root, "dist/index.html"), "utf8")).toContain("Later draft");
    await cli("export", root, "--out", output);
    expect(await readFile(path.join(output, "app/index.html"), "utf8")).toBe("<main>Later draft</main>");
    expect(await readFile(path.join(output, "dist/index.html"), "utf8")).toBe("<main>Published version</main>");
  } finally {
    await rm(root, { recursive: true, force: true });
    await rm(output, { recursive: true, force: true });
  }
}, 30_000);

test("CLI export keeps the verified published tree from pull when the root still projects an earlier release", async () => {
  const root = await appFolder("konae-export-pull-");
  const output = `${root}-out`;
  try {
    const bytes = "<main>Published from pull</main>";
    const sha = createHash("sha256").update(bytes).digest("hex");
    const released = { artifactDigest: createHash("sha256").update("index.html\0").update(sha).digest("hex") };
    await mkdir(path.join(root, "dist"));
    await writeFile(path.join(root, "dist/index.html"), "<main>Earlier release</main>");
    await mkdir(path.join(root, ".konae/pull/dist"), { recursive: true });
    await writeFile(path.join(root, ".konae/pull/dist/index.html"), bytes);
    await writeFile(path.join(root, ".konae/pull/konae.json"), JSON.stringify({ ...settings, released }));
    await writeFile(path.join(root, "konae.json"), JSON.stringify({ ...settings, released }));
    await buildLocal(root, { development: true });
    await rm(path.join(root, ".konae/pull"), { recursive: true });
    await cli("export", root, "--out", output);
    expect(await readFile(path.join(output, "dist/index.html"), "utf8")).toBe(bytes);
  } finally {
    await rm(root, { recursive: true, force: true });
    await rm(output, { recursive: true, force: true });
  }
}, 30_000);
