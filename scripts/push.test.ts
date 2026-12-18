import { Database } from "bun:sqlite";
import { afterEach, describe, expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { searchIndexObjects } from "../src/kernel/search-index";
import { readTar } from "../src/lib/tar";
import { checkFiles, pushData, stageData } from "./push";

const limits = { quotaBytes: 20 * 1024 * 1024, maxFileBytes: 2 * 1024 * 1024 };
const id = (n: number) => `00000000-0000-4000-8000-${String(n).padStart(12, "0")}`;
const folders: string[] = [];
async function folder() { const made = await mkdtemp(path.join(tmpdir(), "konae-push-test-")); folders.push(made); return made; }
afterEach(async () => { for (const made of folders.splice(0)) await rm(made, { recursive: true, force: true }); });

async function appFolder(files: { id: string; name: string; size: number; ownerId?: string }[]) {
  const root = await folder();
  await mkdir(path.join(root, "data/files"), { recursive: true });
  const db = new Database(path.join(root, "data/database.sqlite"));
  db.run("PRAGMA journal_mode=WAL");
  db.run("CREATE TABLE notes(id INTEGER PRIMARY KEY, body TEXT)");
  db.run("INSERT INTO notes(body) VALUES ('a'), ('b')");
  await writeFile(path.join(root, "data/files/index.json"), JSON.stringify(files.map((file) => ({ ...file, type: "text/plain", visibility: "public" }))));
  for (const file of files) await writeFile(path.join(root, `data/files/${file.id}.blob`), new Uint8Array(file.size));
  await writeFile(path.join(root, "data/files/._index.json"), "apple double");
  await writeFile(path.join(root, "data/secrets.sqlite"), "never sent");
  return { root, db };
}

describe("konae push", () => {
  test("stages index.json first and each blob in index order, with rows still in the WAL", async () => {
    const { root, db } = await appFolder([{ id: id(2), name: "b.txt", size: 3 }, { id: id(1), name: "a.txt", size: 600 }]);
    const scratch = await folder();
    const staged = await stageData(root, scratch, limits);
    db.close();
    expect(staged.components.map((component) => component.name)).toEqual(["database", "files"]);
    expect(staged.tables).toEqual([{ name: "notes", rows: 2 }]);
    expect(staged.files).toEqual({ count: 2, bytes: 603 });
    const entries = readTar(new Uint8Array(await readFile(path.join(scratch, "files.tar"))));
    expect(entries.map((entry) => entry.path)).toEqual(["index.json", `${id(2)}.blob`, `${id(1)}.blob`]);
  });

  test("stages rows from a local search database and keeps unrelated triggers for import validation", async () => {
    const { root, db } = await appFolder([]);
    const scratch = await folder();
    const index = { table: "notes", key: "id", columns: ["body"] };
    await mkdir(path.join(root, "app"));
    await writeFile(path.join(root, "app/search.json"), JSON.stringify({ version: 1, indexes: { notes: index } }));
    for (const { definition } of searchIndexObjects("notes", index)) db.run(definition);
    db.run("INSERT INTO __konae_fts_notes(__konae_fts_notes) VALUES('rebuild')");
    db.run("CREATE TRIGGER authored_change AFTER INSERT ON notes BEGIN SELECT 1; END");
    const result = await stageData(root, scratch, limits);
    const copy = new Database(path.join(scratch, "database.sqlite"), { readonly: true });
    try {
      expect(result.tables).toEqual([{ name: "notes", rows: 2 }]);
      expect(copy.query("SELECT name FROM sqlite_schema WHERE name GLOB '__konae_fts_*'").all()).toEqual([]);
      expect(copy.query("SELECT name FROM sqlite_schema WHERE type='trigger'").all()).toEqual([{ name: "authored_change" }]);
      expect(db.query("SELECT rowid FROM __konae_fts_notes WHERE __konae_fts_notes MATCH 'b'").all()).toEqual([{ rowid: 2 }]);
    } finally { copy.close(); db.close(); }
  });

  test("stages accounts and files without requiring a database for an actions-off app", async () => {
    const root = await folder();
    const scratch = await folder();
    await mkdir(path.join(root, "data"), { recursive: true });
    const identity = new Database(path.join(root, "data/identity.sqlite"));
    identity.run("CREATE TABLE app_users(id TEXT PRIMARY KEY)");
    identity.run("INSERT INTO app_users(id) VALUES ('user-1')");
    identity.close();
    const staged = await stageData(root, scratch, limits, false);
    expect(staged.components.map((component) => component.name)).toEqual(["identity"]);
    expect(staged.tables).toEqual([]);
  });

  test("pushes an actions-off app without inspecting or sending a database", async () => {
    const root = await folder();
    await mkdir(path.join(root, "data"), { recursive: true });
    const identity = new Database(path.join(root, "data/identity.sqlite"));
    identity.run("CREATE TABLE app_users(id TEXT PRIMARY KEY)");
    identity.run("INSERT INTO app_users(id) VALUES ('user-1')");
    identity.close();
    const calls: string[] = [];
    const client = {
      call: async (name: string, args?: { operation?: string }) => {
        calls.push(args?.operation ? `${name} ${args.operation}` : name);
        if (name === "project_inspect") return { deployment: { id: "dep_1", projectId: "project_1", modules: { actions: { on: false } }, manifest: { visibility: "public" } } };
        if (name === "platform_describe") return { files: limits };
        if (name === "maintenance_read") return { maintenance: false };
        if (name === "transfer_begin") return { transferId: "transfer_1", chunkBytes: 4096, size: 0, sha256: "" };
        if (name === "project_import") return { imported: true, backup: { id: "backup_1" } };
        if (name === "database_execute") return [{ id: "backup_1" }];
        return {};
      }, cancel: async () => {} };
    const result = await pushData(root, client as never, { id: "project_1", name: "Static app", visibility: "public" }, { yes: true, log: () => {} });
    expect(result.backupId).toBe("backup_1");
    expect(calls).not.toContain("database_execute inspect");
    expect(calls).toContain("project_import");
  });

  test("push preserves mixed passkeys and the signup policy in the identity package", async () => {
    const root = await folder();
    await mkdir(path.join(root, "data"), { recursive: true });
    const identity = new Database(path.join(root, "data/identity.sqlite"));
    identity.exec("CREATE TABLE app_users(id TEXT PRIMARY KEY, handle TEXT); INSERT INTO app_users VALUES ('email',NULL); CREATE TABLE passkeys(user_id TEXT, revoked INTEGER); INSERT INTO passkeys VALUES ('email',NULL);");
    identity.close();
    const methods: ("password" | "google" | "passkey")[] = ["password", "google", "passkey"];
    const signupPolicy = { mode: "invitation" as const, allowlist: [] };
    let manifest: unknown;
    const client = {
      call: async (name: string, args?: { package?: { manifest: unknown } }) => {
        if (name === "project_inspect") return { deployment: { id: "p", modules: { actions: { on: false } } } };
        if (name === "platform_describe") return { files: limits };
        if (name === "transfer_begin") return { transferId: "t", chunkBytes: 4096 };
        if (name === "project_import") {
          manifest = args?.package?.manifest;
          return { imported: true, backup: { id: "backup" } };
        }
        if (name === "database_execute") return [{ id: "backup" }];
        return {};
      }, cancel: async () => {},
    };
    await pushData(root, client as never, { id: "p", name: "Mixed", visibility: "private", signInMethods: methods, signupPolicy }, { yes: true, log: () => {} });
    expect(manifest).toMatchObject({ signInMethods: methods, signupPolicy });
  });

  test("refuses a file over the per-file limit, naming the largest and the totals", async () => {
    const { root } = await appFolder([{ id: id(1), name: "small.png", size: 10 }, { id: id(2), name: "big.mov", size: 3 * 1024 * 1024 }, { id: id(3), name: "bigger.mov", size: 5 * 1024 * 1024 }]);
    const refusal = await checkFiles(path.join(root, "data/files"), limits, undefined).catch((error: Error) => error.message);
    expect(refusal).toContain("2 files are over this installation's limit of 2 MiB per file");
    expect(refusal).toContain(`The largest is bigger.mov (${id(3)}) at 5 MiB.`);
    expect(refusal).toContain("3 files in data/files/index.json come to 8.0 MiB");
    expect(refusal).toContain("Nothing was sent.");
  });

  test("refuses files over the quota and an owner the accounts lack", async () => {
    const { root } = await appFolder([{ id: id(1), name: "a", size: 1500 }, { id: id(2), name: "b", size: 1500 }]);
    const quota = await checkFiles(path.join(root, "data/files"), { quotaBytes: 2048, maxFileBytes: 2048 }, undefined).catch((error: Error) => error.message);
    expect(quota).toContain("2 files in data/files/index.json come to 2.9 KiB, over this installation's quota of 2 KiB per app");
    await writeFile(path.join(root, "data/files/index.json"), JSON.stringify([{ id: id(1), name: "a", size: 1500, ownerId: "user-1" }]));
    const owner = await checkFiles(path.join(root, "data/files"), limits, new Set(["user-2"])).catch((error: Error) => error.message);
    expect(owner).toContain("belongs to account user-1");
  });

  test("refuses a blob whose size the index does not give", async () => {
    const { root } = await appFolder([{ id: id(1), name: "a", size: 4 }]);
    await writeFile(path.join(root, `data/files/${id(1)}.blob`), "longer than four");
    const refusal = await checkFiles(path.join(root, "data/files"), limits, undefined).catch((error: Error) => error.message);
    expect(refusal).toContain("is 16 bytes, but data/files/index.json says 4");
  });
});
