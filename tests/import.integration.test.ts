import { Database } from "bun:sqlite";
import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { pushData } from "../scripts/push";
import { McpClient, encodeBase64, type Transfer } from "../src/mcp/client";
import type { PackageManifest } from "../src/lib/portable-package";
import { account, appFetch, buildKernel, release, runtime, startKernel, type Kernel } from "./kernel-harness";

let root: string;
let kernel: Kernel;

const actions = { version: 1, actions: {
  "notes.add": { kind: "mutation", access: "authenticated", statement: "INSERT INTO notes(title, user_id) VALUES(?1, ?2)", bindings: [{ source: "input", key: "title", type: "string", maxLength: 100 }, { source: "actor", field: "id" }] },
  "notes.all": { kind: "query", access: "authenticated", statement: "SELECT title FROM notes ORDER BY id LIMIT 50", bindings: [] } } };
const schema = "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY, title TEXT NOT NULL, user_id TEXT NOT NULL, extra TEXT);";
const slimmer = "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY, title TEXT NOT NULL, user_id TEXT NOT NULL);";
const payload = (id: string, schemaSql = schema, page = "v1") => ({
  project: { id, name: "Imported", slug: "imported", manifest: { version: 1, visibility: "public" }, files: { "schema.sql": schemaSql, "actions.json": JSON.stringify(actions) } },
  visibility: "public",
  artifact: { version: 1, entrypoint: "index.html", files: { "index.html": `<!doctype html><main>${page}</main>` } },
});

beforeAll(async () => {
  await buildKernel();
  root = await mkdtemp(path.join(tmpdir(), "konae-import-"));
  const port = Number(process.env.KONAE_IMPORT_TEST_PORT) || 19900 + Math.floor(Math.random() * 90);
  kernel = await startKernel({ port, data: path.join(root, "data"), setupKey: "import-setup-secret", ownerEmail: "owner@import.test" });
}, 300_000);

afterAll(async () => { await kernel?.stop(); if (root) await rm(root, { recursive: true, force: true }); });

async function exportedPackage(deploymentId: string, projectId: string) {
  const exported = await kernel.owner.call<{ manifest: PackageManifest; downloads: Record<string, Transfer>; folder: Transfer }>("project_export", { projectId: projectId });
  const components: Record<string, string> = {};
  try {
    for (const content of exported.manifest.contents) {
      const bytes = await kernel.owner.download(exported.downloads[content.name]);
      components[content.name] = (await kernel.owner.upload(bytes, projectId, content.name)).transferId;
    }
  } finally {
    for (const transfer of Object.values(exported.downloads)) await kernel.owner.cancel(transfer.transferId).catch(() => {});
    await kernel.owner.cancel(exported.folder.transferId).catch(() => {});
  }
  return { manifest: exported.manifest, components };
}

test("an import replaces data, sources or both after a backup, keeps sessions, and restore brings the app back", async () => {
  const id = "import_app";
  await kernel.owner.call("project_create", { projectId: id, name: "Imported" });
  const { receipt } = await release(kernel.owner, { ...payload(id), initialSignupPolicy: { mode: "open" } }, id);
  const deploymentId = receipt.id;
  const anaCookie = await account(kernel, receipt.hostname, "signup", "ana@import.test");
  const ana = runtime(kernel, receipt.hostname, anaCookie);
  await ana.call("actions_invoke", { name: "notes.add", input: { title: "first" } });
  const exported = await exportedPackage(deploymentId, id);

  await ana.call("actions_invoke", { name: "notes.add", input: { title: "second" } });
  await account(kernel, receipt.hostname, "signup", "bo@import.test");
  const titles = async () => (await ana.call<{ title: string }[]>("actions_invoke", { name: "notes.all", input: {} })).map((row) => row.title);
  const emails = async () => (await kernel.owner.call<{ users: { email: string }[] }>("app_users_list", { projectId: id })).users.map((user) => user.email);
  expect(await titles()).toEqual(["first", "second"]);

  await kernel.owner.call("maintenance_set", { projectId: id, on: true });
  expect(await kernel.owner.call("project_inspect", { projectId: id })).toMatchObject({ deployment: { maintenance: true } });
  const data = await kernel.owner.call<{ imported: boolean; backup: { id: string; label: string; holds: string[] } }>("project_import", { projectId: id, replace: "data", package: exported });
  for (const transferId of Object.values(exported.components)) await kernel.owner.cancel(transferId).catch(() => {});
  expect(data).toMatchObject({ imported: true, backup: { label: "Before import", holds: ["data"] } });
  await kernel.owner.call("maintenance_set", { projectId: id, on: false });
  expect(await titles()).toEqual(["first"]);
  expect(await emails()).toEqual(["ana@import.test"]);

  const backups = await kernel.owner.call<{ id: string; holds: string[] }[]>("database_execute", { projectId: id, operation: "list-backups" });
  expect(backups.find((backup) => backup.id === data.backup.id)?.holds).toEqual(["data"]);
  const restored = await kernel.owner.call<{ holds: string[]; before: { label: string } }>("database_execute", { projectId: id, operation: "restore-backup", input: { backupId: data.backup.id } });
  expect(restored).toMatchObject({ holds: ["data"], before: { label: "Before restore" } });
  expect(await titles()).toEqual(["first", "second"]);
  expect(await emails()).toEqual(["ana@import.test", "bo@import.test"]);

  const logo = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0, 0xff]);
  const plain = payload(id, slimmer, "v2");
  const dropping = { ...plain, project: { ...plain.project, files: { ...plain.project.files, "public/logo.png": encodeBase64(logo) }, encodings: { "public/logo.png": "base64" } } };
  const upload = await kernel.owner.upload(new TextEncoder().encode(JSON.stringify(dropping)), id);
  const inspect = () => kernel.owner.call("project_inspect", { projectId: id });
  const listBackups = () => kernel.owner.call("database_execute", { projectId: id, operation: "list-backups" });
  const journal = path.join(root, "data", ".copy-operations");
  const [beforeInspect, beforeBackups, beforeJournal] = await Promise.all([inspect(), listBackups(), readdir(journal)]);
  const asked = await kernel.owner.call<{ imported: boolean; schema: { confirmation: string; losses: unknown[] } }>("project_import", { projectId: id, replace: "sources", transferId: upload.transferId });
  expect(asked.imported).toBe(false);
  expect(asked.schema.losses).toHaveLength(1);
  expect(await inspect()).toEqual(beforeInspect);
  expect(await listBackups()).toEqual(beforeBackups);
  expect(await readdir(journal)).toEqual(beforeJournal);
  expect(await titles()).toEqual(["first", "second"]);
  const sources = await kernel.owner.call<{ imported: boolean; backup: { holds: string[] } }>("project_import", { projectId: id, replace: "sources", transferId: upload.transferId, confirmSchema: asked.schema.confirmation });
  await kernel.owner.cancel(upload.transferId);
  expect(sources).toMatchObject({ imported: true, backup: { holds: ["sources"] } });
  const read = await kernel.owner.call<{ revision: number; transfer: Transfer }>("project_sources_read", { projectId: id });
  expect(read.revision).toBeGreaterThan(0);
  const saved = JSON.parse(new TextDecoder().decode(await kernel.owner.download(read.transfer))) as { files: Record<string, string>; encodings?: Record<string, string> };
  expect(saved.files["schema.sql"]).toBe(slimmer);
  expect(saved.encodings).toEqual({ "public/logo.png": "base64" });
  expect(new Uint8Array(await readFile(path.join(root, "data", "apps", id, "app", "public", "logo.png")))).toEqual(logo);

  const again = await exportedPackage(deploymentId, id);
  const both = payload(id, schema, "v3");
  const { artifact: baseArtifact, ...releasePayload } = both;
  const artifact = {
...baseArtifact, files: {...baseArtifact.files, "public/logo.png": encodeBase64(logo) }, encodings: { "public/logo.png": "base64" } };
  const { files, ...project } = releasePayload.project;
  const bothUpload = await kernel.owner.upload(new TextEncoder().encode(JSON.stringify({ ...releasePayload, project })), id);
  const sourceUpload = await kernel.owner.upload(new TextEncoder().encode(JSON.stringify({ files, directories: ["empty"] })), id);
  const artifactUpload = await kernel.owner.upload(new TextEncoder().encode(JSON.stringify(artifact)), id);
  const args = { projectId: id, replace: "both", transferId: bothUpload.transferId, sourcesTransferId: sourceUpload.transferId, artifactTransferId: artifactUpload.transferId, package: again };
  await ana.call("actions_invoke", { name: "notes.add", input: { title: "added after export" } });
  const newCookie = await account(kernel, receipt.hostname, "signup", "after-export@import.test");
  const afterExport = runtime(kernel, receipt.hostname, newCookie);
  const beforeImport = await inspect();
  const catalogue = new Database(path.join(kernel.data, "konae.sqlite"));
  try {
    catalogue.exec(`CREATE TRIGGER refuse_import_update BEFORE UPDATE OF revision ON projects
      WHEN OLD.id = 'import_app'
      BEGIN SELECT RAISE(ABORT, 'fixture catalogue write refused'); END;`);
    await expect(kernel.owner.call("project_import", args)).rejects.toThrow("fixture catalogue write refused");
    expect(await inspect()).toEqual(beforeImport);
    expect(await titles()).toEqual(["first", "second", "added after export"]);
    expect(await afterExport.call("actions_invoke", { name: "notes.all" })).toHaveLength(3);
    expect(await (await appFetch(kernel, receipt.hostname, "/")).text()).toContain("<main>v2</main>");
    expect(await readdir(journal)).toEqual(beforeJournal);
  } finally {
    catalogue.exec("DROP TRIGGER IF EXISTS refuse_import_update");
    catalogue.close();
  }
  await kernel.stop();
  await kernel.start();
  expect(await titles()).toEqual(["first", "second", "added after export"]);
  expect(await (await appFetch(kernel, receipt.hostname, "/")).text()).toContain("<main>v2</main>");
  const replaced = await kernel.owner.call<{ imported: boolean; backup: { holds: string[] } }>("project_import", args);
  for (const transferId of [bothUpload.transferId, sourceUpload.transferId, artifactUpload.transferId]) await kernel.owner.cancel(transferId);
  for (const transferId of Object.values(again.components)) await kernel.owner.cancel(transferId).catch(() => {});
  expect(replaced).toMatchObject({ imported: true, backup: { holds: ["data", "sources"] } });
  expect(await readdir(path.join(root, "data", "apps", id, "app", "empty"))).toEqual([]);
  expect(new Uint8Array(await readFile(path.join(root, "data", "apps", id, "dist", "public", "logo.png")))).toEqual(logo);
  await ana.call("actions_invoke", { name: "notes.add", input: { title: "third" } });
  expect(await titles()).toEqual(["first", "second", "third"]);

  await expect(kernel.owner.call("project_import", { projectId: id, replace: "data" })).rejects.toThrow("Pass package exactly when replace is data or both.");
}, 180_000);

test("a refused publication import removes the new Files index when the app never had one", async () => {
  const source = "import_files_source";
  const destination = "import_files_destination";
  const deploy = async (id: string) => {
    await kernel.owner.call("project_create", { projectId: id, name: "Files import" });
    const request = payload(id, schema, "previous");
    return (await release(kernel.owner, { ...request, initialModules: { auth: { on: true }, files: { on: true } }, initialSignupPolicy: { mode: "open" } }, id)).receipt;
  };
  const from = await deploy(source);
  const to = await deploy(destination);
  const writer = runtime(kernel, from.hostname, await account(kernel, from.hostname, "signup", "files@import.test"));
  const content = await writer.upload(new TextEncoder().encode("File from the source app"));
  try {
    await writer.call("files_upload", { transferId: content.transferId, name: "import.txt", type: "text/plain", visibility: "public" });
  } finally {
    await writer.cancel(content.transferId);
  }
  const backup = await exportedPackage(from.id, destination);
  const upload = await kernel.owner.upload(new TextEncoder().encode(JSON.stringify(payload(destination, schema, "candidate"))), destination);
  const index = Bun.file(path.join(kernel.data, "apps", destination, "data", "files", "index.json"));
  const catalogue = new Database(path.join(kernel.data, "konae.sqlite"));
  try {
    expect(await index.exists()).toBe(false);
    catalogue.exec(`CREATE TRIGGER refuse_import_files BEFORE UPDATE OF revision ON projects
      WHEN OLD.id = 'import_files_destination' BEGIN SELECT RAISE(ABORT, 'fixture catalogue refusal'); END;`);
    await expect(kernel.owner.call("project_import", { projectId: destination, replace: "both", transferId: upload.transferId, package: backup }))
      .rejects.toThrow("fixture catalogue refusal");
    expect(await index.exists()).toBe(false);
    expect(await runtime(kernel, to.hostname).call("files_list")).toEqual([]);
    expect(await (await appFetch(kernel, to.hostname, "/")).text()).toContain("<main>previous</main>");
  } finally {
    catalogue.exec("DROP TRIGGER IF EXISTS refuse_import_files");
    catalogue.close();
    for (const id of [upload.transferId, ...Object.values(backup.components)]) await kernel.owner.cancel(id).catch(() => {});
  }
}, 120_000);

test("invalid release settings refuse before a both import changes live rows or files", async () => {
  const id = "import_invalid_contact";
  await kernel.owner.call("project_create", { projectId: id, name: "Invalid contact import" });
  const { receipt } = await release(kernel.owner, { ...payload(id), initialSignupPolicy: { mode: "open" } }, id);
  const deploymentId = receipt.id;
  const ana = runtime(kernel, receipt.hostname, await account(kernel, receipt.hostname, "signup", "invalid-contact@import.test"));
  await ana.call("actions_invoke", { name: "notes.add", input: { title: "exported row" } });
  const exported = await exportedPackage(deploymentId, id);
  await ana.call("actions_invoke", { name: "notes.add", input: { title: "live row" } });

  const appPath = path.join(root, "data", "apps", id, "app", "actions.json");
  const distPath = path.join(root, "data", "apps", id, "dist", "index.html");
  const beforeApp = await readFile(appPath);
  const beforeDist = await readFile(distPath);
  const beforeProject = await kernel.owner.call<{ project: { name: string; slug: string; manifest: unknown }; sourcesRevision: number; deployment: { artifactVersion: string } }>("project_inspect", { projectId: id });
  const beforeContact = await kernel.owner.call("contact_email_read", { projectId: id });
  const invalid = { ...payload(id, schema, "must not publish"), contactEmail: "invalid" };
  const upload = await kernel.owner.upload(new TextEncoder().encode(JSON.stringify(invalid)), id);
  try {
    await expect(kernel.owner.call("project_import", {
      projectId: deploymentId,
      replace: "both", transferId: upload.transferId, package: exported })).rejects.toThrow("The contact email is not a valid email address.");
  } finally {
    await kernel.owner.cancel(upload.transferId).catch(() => {});
    for (const transferId of Object.values(exported.components)) await kernel.owner.cancel(transferId).catch(() => {});
  }

  expect((await ana.call<{ title: string }[]>("actions_invoke", { name: "notes.all" })).map((row) => row.title)).toEqual(["exported row", "live row"]);
  expect(await readFile(appPath)).toEqual(beforeApp);
  expect(await readFile(distPath)).toEqual(beforeDist);
  expect(await kernel.owner.call("project_inspect", { projectId: id })).toMatchObject(beforeProject);
  expect(await kernel.owner.call("contact_email_read", { projectId: id })).toEqual(beforeContact);
}, 120_000);


test("release_read proves the named publication after the next release", async () => {
  const projectId = "release_receipt_read";
  await kernel.owner.call("project_create", { projectId, name: "Release receipt" });
  const first = await release(kernel.owner, payload(projectId, schema, "first release"), projectId);
  const next = await release(kernel.owner, payload(projectId, schema, "next release"), projectId);
  expect(next.receipt).not.toEqual(first.receipt);
  const before = await kernel.owner.call("project_inspect", { projectId });
  expect(await kernel.owner.call("release_read", { projectId, planId: first.plan.planId })).toMatchObject({
    receipt: first.receipt, planId: first.plan.planId, projectId, sourcesRevision: 1 });
  await expect(kernel.owner.call("release_read", { projectId: "import_app", planId: first.plan.planId })).rejects.toThrow("Release plan not found");
  const grant = await kernel.owner.call<{ token: string; tokenId: string }>("token_create", { scopes: ["read"], projectIds: [projectId], ttlSeconds: 300 });
  const reader = new McpClient(new URL("/mcp", kernel.url).href, { token: grant.token });
  const args = { projectId, planId: first.plan.planId };
  expect(await reader.call("release_read", args)).toMatchObject({ receipt: first.receipt });
  await kernel.owner.call("token_revoke", { tokenId: grant.tokenId });
  await expect(reader.call("release_read", args)).rejects.toThrow();
  expect(await kernel.owner.call("project_inspect", { projectId })).toEqual(before);
});

test("push imports rows from an indexed app database and rebuilds the published search", async () => {
  const id = "import_search_app";
  await kernel.owner.call("project_create", { projectId: id, name: "Search import" });
  const input = payload(id);
  const search = JSON.stringify({ version: 1, indexes: { notes: { table: "notes", key: "id", columns: ["title"] } } });
  const body = { ...input, project: { ...input.project, files: {
    ...input.project.files,
    "search.json": search,
    "actions.json": JSON.stringify({ version: 1, actions: {
      "notes.find": {
        kind: "query", access: "anonymous",
        statement: "SELECT notes.title FROM notes JOIN __konae_fts_notes ON notes.id=__konae_fts_notes.rowid WHERE __konae_fts_notes MATCH ?1 LIMIT 10",
        bindings: [{ source: "input", key: "text", type: "string", maxLength: 100 }] } } }) } } };
  const { receipt } = await release(kernel.owner, body, id);
  const folder = path.join(root, "search-push");
  await mkdir(path.join(folder, "app"), { recursive: true });
  await mkdir(path.join(folder, "data"), { recursive: true });
  await writeFile(path.join(folder, "app", "search.json"), search);
  const localFile = path.join(folder, "data", "database.sqlite");
  const deployedDb = new Database(path.join(kernel.data, "apps", id, "data", "database.sqlite"), { readwrite: true, create: false });
  try { deployedDb.run("VACUUM INTO ?", [localFile]); } finally { deployedDb.close(); }
  const local = new Database(localFile);
  try {
    local.run("INSERT INTO notes(title,user_id) VALUES('Canción','local')");
    expect(local.query("SELECT rowid FROM __konae_fts_notes WHERE __konae_fts_notes MATCH 'cancion'").all()).toEqual([{ rowid: 1 }]);
  } finally { local.close(); }
  await pushData(folder, kernel.owner, { id, name: "Search import", visibility: "public" }, { yes: true, log: () => {} });
  expect(await runtime(kernel, receipt.hostname).call("actions_invoke", { name: "notes.find", input: { text: "cancion" } })).toEqual([{ title: "Canción" }]);
});
