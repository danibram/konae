import { Database } from "bun:sqlite";
import { mkdtemp, readFile, stat } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import type { McpClient, Transfer } from "../src/mcp/client";
import { packageComponentLimits, packageFormat, packageVersion, type PackageComponentName, type PackageContent, type PackageManifest } from "../src/lib/portable-package";
import { parseSearch, searchIndexObjects, SEARCH_FILE } from "../src/kernel/search-index";
import { DATA_FOLDER, SOURCES_FOLDER, type AppSettings } from "../src/lib/app-folder";
import { describeSchemaChange, type SchemaChange } from "../src/deployments/release";
import { checksumFile, uploadFromFile, writeTarFile } from "./package-files";
import { errorMessage } from "./events";
import { exists } from "./pull";
import { withScratchDirectory } from "./build-scratch";

export type FileLimits = { quotaBytes: number; maxFileBytes: number };
const DEFAULT_LIMITS: FileLimits = { quotaBytes: 20 * 1024 * 1024, maxFileBytes: 2 * 1024 * 1024 };

export type IndexedFile = { id: string; name: string; size: number; blob: string };

export type Staged = { name: PackageComponentName; file: string; size: number; sha256: string };

export type LocalData = {
  components: Staged[];
  tables: { name: string; rows: number }[];
  accounts?: number;
  passkeys?: boolean;
  files?: { count: number; bytes: number };
};

const NOTHING_SENT = "Nothing was sent.";

export function bytes(value: number) {
  const mib = 1024 * 1024;
  if (value >= mib) return value % mib === 0 ? `${value / mib} MiB` : `${(value / mib).toFixed(1)} MiB`;
  if (value >= 1024) return value % 1024 === 0 ? `${value / 1024} KiB` : `${(value / 1024).toFixed(1)} KiB`;
  return value === 1 ? "1 byte" : `${value} bytes`;
}

export async function fileLimits(client: Pick<McpClient, "call">): Promise<FileLimits> {
  const described = await client.call<{ files?: Partial<FileLimits> }>("platform_describe");
  const { quotaBytes, maxFileBytes } = described.files ?? {};
  return Number.isSafeInteger(quotaBytes) && Number.isSafeInteger(maxFileBytes) ? { quotaBytes: quotaBytes!, maxFileBytes: maxFileBytes! } : DEFAULT_LIMITS;
}

export async function checkFiles(directory: string, limits: FileLimits, accounts: Set<string> | undefined): Promise<{ index: Uint8Array; files: IndexedFile[] }> {
  const where = path.join(DATA_FOLDER, "files", "index.json");
  let index: Uint8Array;
  try { index = new Uint8Array(await readFile(path.join(directory, "index.json"))); }
  catch (error) {
    if ((error as NodeJS.ErrnoException).code === "ENOENT") return { index: new TextEncoder().encode("[]"), files: [] };
    throw error;
  }
  let parsed: unknown;
  try { parsed = JSON.parse(new TextDecoder().decode(index)); } catch { throw Error(`${where} is not valid JSON. ${NOTHING_SENT}`); }
  if (!Array.isArray(parsed)) throw Error(`${where} must be a JSON array of files. ${NOTHING_SENT}`);
  const files: IndexedFile[] = [];
  const seen = new Set<string>();
  for (const entry of parsed as Record<string, unknown>[]) {
    const id = entry?.id;
    if (typeof id !== "string" || id.length !== 36 || !/^[0-9a-fA-F-]+$/.test(id)) throw Error(`${where} lists a file whose id is not 36 hexadecimal digits and dashes: ${JSON.stringify(id)}. ${NOTHING_SENT}`);
    if (seen.has(id)) throw Error(`${where} lists file ${id} twice. ${NOTHING_SENT}`);
    seen.add(id);
    const size = entry.size;
    if (!Number.isSafeInteger(size) || (size as number) < 0) throw Error(`${where} gives file ${id} no size in bytes. ${NOTHING_SENT}`);
    const blob = path.join(directory, `${id}.blob`);
    const actual = await stat(blob).then((info) => info.size, () => undefined);
    if (actual === undefined) throw Error(`${where} lists file ${id}, but ${path.join(DATA_FOLDER, "files", `${id}.blob`)} is missing. Put the bytes there or remove the entry. ${NOTHING_SENT}`);
    if (actual !== size) throw Error(`${path.join(DATA_FOLDER, "files", `${id}.blob`)} is ${actual} bytes, but ${where} says ${size}. Make the index give its real size. ${NOTHING_SENT}`);
    const owner = entry.ownerId;
    if (owner !== undefined && owner !== null) {
      if (typeof owner !== "string" || !/^[A-Za-z0-9_-]{1,80}$/.test(owner)) throw Error(`${where} gives file ${id} an invalid ownerId. ${NOTHING_SENT}`);
      if (!accounts?.has(owner)) {
        const where = accounts ? `${path.join(DATA_FOLDER, "identity.sqlite")} does not hold` : `is in no ${path.join(DATA_FOLDER, "identity.sqlite")}, and the import checks owners against the accounts it receives`;
        throw Error(`File ${id} belongs to account ${owner}, which ${where}. Add the account, or remove ownerId from the file. ${NOTHING_SENT}`);
      }
    }
    files.push({ id, name: typeof entry.name === "string" ? entry.name : "file", size: size as number, blob });
  }
  const total = files.reduce((sum, file) => sum + file.size, 0);
  const totals = `${files.length} file${files.length === 1 ? "" : "s"} in ${where} come to ${bytes(total)}`;
  const oversized = files.filter((file) => file.size > limits.maxFileBytes).sort((a, b) => b.size - a.size);
  if (oversized.length > 0) {
    const largest = oversized[0];
    throw Error([
      `${oversized.length === 1 ? "One file is" : `${oversized.length} files are`} over this installation's limit of ${bytes(limits.maxFileBytes)} per file (KONAE_FILE_MAX_BYTES).`,
      `The largest is ${largest.name} (${largest.id}) at ${bytes(largest.size)}.`,
      `${totals}, and the quota is ${bytes(limits.quotaBytes)} per app (KONAE_FILES_QUOTA_BYTES).`,
      `Remove ${oversized.length === 1 ? "its entry" : "their entries"} from ${where} and ${oversized.length === 1 ? "its" : "their"} <id>.blob beside it, or ask the operator to raise KONAE_FILE_MAX_BYTES. ${NOTHING_SENT}`,
    ].join(" "));
  }
  if (total > limits.quotaBytes) {
    const largest = [...files].sort((a, b) => b.size - a.size)[0];
    throw Error([
      `${totals}, over this installation's quota of ${bytes(limits.quotaBytes)} per app (KONAE_FILES_QUOTA_BYTES).`,
      `The largest is ${largest.name} (${largest.id}) at ${bytes(largest.size)}.`,
      `Remove entries from ${where} with their <id>.blob files, or ask the operator to raise KONAE_FILES_QUOTA_BYTES. ${NOTHING_SENT}`,
    ].join(" "));
  }
  return { index, files };
}

function countRows(file: string) {
  const db = new Database(file, { readonly: true });
  try {
    const names = db.query<{ name: string }, []>("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name").all().map((row) => row.name);
    return names.map((name) => ({ name, rows: db.query<{ n: number }, []>(`SELECT COUNT(*) AS n FROM "${name.replaceAll('"', '""')}"`).get()!.n }));
  } finally { db.close(); }
}

function snapshot(source: string, target: string) {
  const db = new Database(source, { readwrite: true, create: false });
  try { db.run("VACUUM INTO ?", [target]); } finally { db.close(); }
}

async function discardDeclaredSearchIndexes(root: string, copy: string) {
  const db = new Database(copy);
  try {
    if (!db.query("SELECT 1 FROM sqlite_schema WHERE name GLOB '__konae_fts_*' LIMIT 1").get()) return;
    const source = await readFile(path.join(root, SOURCES_FOLDER, SEARCH_FILE), "utf8").catch((error: NodeJS.ErrnoException) => {
      if (error.code === "ENOENT") return undefined;
      throw error;
    });
    const indexes = parseSearch(source);
    if (!indexes.size) return;
    const stored = db.query<{ sql: string }, [string]>("SELECT sql FROM sqlite_schema WHERE name=? COLLATE NOCASE");
    let changed = false;
    db.transaction(() => {
      for (const [name, index] of indexes) {
        const [table, ...triggers] = searchIndexObjects(name, index);
        if (![table, ...triggers].every((object) => stored.get(object.name)?.sql === object.definition)) continue;
        for (const trigger of triggers) db.run(`DROP TRIGGER "${trigger.name}"`);
        db.run(`DROP TABLE "${table.name}"`);
        changed = true;
      }
    })();
    if (changed) db.run("VACUUM");
  } finally { db.close(); }
}

function mcpArray<T>(answer: T[] | { result: T[] }): T[] {
  return Array.isArray(answer) ? answer : answer.result;
}

export async function stageData(root: string, scratch: string, limits: FileLimits, databaseRequired = true): Promise<LocalData> {
  const data = path.join(root, DATA_FOLDER);
  const source = (name: string) => path.join(data, name);
  if (databaseRequired && !(await exists(source("database.sqlite")))) throw Error(`${path.join(DATA_FOLDER, "database.sqlite")} does not exist in ${root}, so there is no data to push. Run dev, pull and dev --reset, or write data/ as docs/guides/bring-existing-data.md says.`);
  const components: Staged[] = [];
  const add = async (name: PackageComponentName, file: string) => {
    const sized = await checksumFile(file);
    const limit = name === "files" ? Infinity : packageComponentLimits[name];
    if (sized.size > limit) throw Error(`The ${name} component is ${bytes(sized.size)}; the Kernel takes at most ${bytes(limit)}. ${NOTHING_SENT}`);
    components.push({ name, file, ...sized });
  };
  const result: LocalData = { components, tables: [] };
  let accounts: Set<string> | undefined;
  for (const [name, file] of [["database", "database.sqlite"], ["identity", "identity.sqlite"], ["usage", "usage.sqlite"]] as const) {
    if (!(await exists(source(file)))) continue;
    const copy = path.join(scratch, file);
    snapshot(source(file), copy);
    if (name === "database") {
      await discardDeclaredSearchIndexes(root, copy);
      result.tables = countRows(copy);
    }
    if (name === "identity") {
      const db = new Database(copy);
      try {
        db.run("PRAGMA journal_mode=DELETE");
        db.run("PRAGMA secure_delete=ON");
        for (const table of ["app_sessions", "passkey_challenges", "passkey_links", "entry_links", "account_challenges"]) {
          if (db.query("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?").get(table)) db.run(`DELETE FROM ${table}`);
        }
        if (db.query("SELECT 1 FROM sqlite_master WHERE type='table' AND name='passkeys'").get()) {
          result.passkeys = Boolean(db.query("SELECT 1 FROM app_users WHERE handle IS NOT NULL OR EXISTS (SELECT 1 FROM passkeys WHERE revoked IS NULL) LIMIT 1").get());
        }
        const has = db.query("SELECT 1 FROM sqlite_master WHERE type='table' AND name='app_users'").get();
        if (!has) throw Error(`${path.join(DATA_FOLDER, "identity.sqlite")} has no app_users table, so it is not an accounts file. ${NOTHING_SENT}`);
        accounts = new Set(db.query<{ id: string }, []>("SELECT id FROM app_users").all().map((row) => row.id));
        result.accounts = accounts.size;
      } finally { db.close(); }
    }
    await add(name, copy);
  }
  if (await stat(source("files")).then((info) => info.isDirectory(), () => false)) {
    const { index, files } = await checkFiles(source("files"), limits, accounts);
    const archive = path.join(scratch, "files.tar");
    await writeTarFile(archive, [{ path: "index.json", contents: index, mode: 0o600 }, ...files.map((file) => ({ path: `${file.id}.blob`, file: file.blob, size: file.size }))]);
    await add("files", archive);
    result.files = { count: files.length, bytes: files.reduce((sum, file) => sum + file.size, 0) };
  }
  components.sort((a, b) => order.indexOf(a.name) - order.indexOf(b.name));
  return result;
}
const order: PackageComponentName[] = ["database", "identity", "files", "usage"];

export function pushManifest(deployment: { id: string; projectId: string }, visibility: "public" | "private", components: Staged[]): PackageManifest {
  return {
    format: packageFormat, version: packageVersion, packageId: crypto.randomUUID(), createdAt: Date.now(),
    deploymentId: deployment.id, projectId: deployment.projectId, visibility, publishedRevision: 0,
    contents: components.map(({ name, size, sha256 }): PackageContent => ({ name, size, sha256 })), excluded: [] };
}

type Inspected = { name: string; totalRows: number }[];
async function remoteRows(client: Pick<McpClient, "call">, deploymentId: string) {
  const answer = await client.call<Inspected | { result: Inspected }>("database_execute", { projectId: deploymentId, operation: "inspect" });
  return new Map(mcpArray(answer).map((table) => [table.name, table.totalRows]));
}

export function rowsTable(local: { name: string; rows: number }[], remote: Map<string, number> | undefined, headings: [string, string]) {
  const names = [...new Set([...local.map((table) => table.name), ...(remote?.keys() ?? [])])].sort();
  const here = new Map(local.map((table) => [table.name, table.rows]));
  const width = Math.max(5, ...names.map((name) => name.length));
  const cell = (value: number | undefined) => String(value ?? "-").padStart(10);
  return [`  ${"table".padEnd(width)} ${headings[0].padStart(10)} ${headings[1].padStart(10)}`,
    ...names.map((name) => `  ${name.padEnd(width)} ${cell(here.get(name))} ${remote ? cell(remote.get(name)) : "".padStart(10)}`)];
}

export type PushOptions = { yes: boolean; confirmSchema?: string; log?: (line: string) => void };

export type Pushed = { backupId: string; deploymentId: string; leftInMaintenance: boolean };

export async function pushData(root: string, client: McpClient, project: Pick<AppSettings, "id" | "name" | "visibility" | "signInMethods" | "signupPolicy">, options: PushOptions): Promise<Pushed> {
  const log = options.log ?? console.log;
  const inspected = await client.call<{ deployment?: { id: string; url?: string; projectId?: string; manifest?: { visibility?: string }; modules?: Record<string, { on?: boolean }> } | null }>("project_inspect", { projectId: project.id });
  const deployment = inspected.deployment;
  if (!deployment) throw Error("This project has no Deployment to push to. Publish it first.");
  const actionsOn = deployment.modules?.actions?.on !== false;
  const limits = await fileLimits(client);
  return withScratchDirectory(mkdtemp(path.join(tmpdir(), "konae-push-")), async (scratch) => {
    const transfers: Transfer[] = [];
    const local = await stageData(root, scratch, limits, actionsOn);
    const passkeys = local.passkeys || project.signInMethods?.includes("passkey");
    const before = actionsOn ? await remoteRows(client, deployment.id) : undefined;
    const sent = local.components.map((component) => component.name);
    log(`push replaces the data of ${project.name} at ${deployment.url ?? deployment.id} with ${path.join(root, DATA_FOLDER)}. Rows are never merged.`);
    for (const line of rowsTable(local.tables, before, ["here", "published"])) log(line);
    log(`  accounts: ${local.accounts === undefined ? "no identity.sqlite here, so the published accounts stay"
      : local.accounts === 0 ? "identity.sqlite here holds none, so every published account goes. Move identity.sqlite out of data/ to keep them"
      : `${local.accounts} here replace the published ones`}`);
    log(`  files: ${local.files ? `${local.files.count} here (${bytes(local.files.bytes)}) replace the published ones` : "no data/files here, so the published files stay"}`);
    log(`  usage: ${sent.includes("usage") ? "usage.sqlite here replaces the published Usage and Signals" : "no usage.sqlite here, so the published Usage and Signals are removed"}`);
    log(`It sends ${local.components.map((component) => `${component.name} ${bytes(component.size)}`).join(", ")}. The app keeps its ${passkeys && local.accounts !== undefined ? "" : "sessions, "}API keys, Signup Policy, sign-in methods, secrets and address.`);
    if (passkeys && local.accounts !== undefined) log("Replacing passkey accounts ends their sessions. A new hostname requires enrollment again.");
    if (!options.yes) throw Error(`${NOTHING_SENT} To replace the published data with this, run push again with --yes.`);

    const paused = (await client.call<{ maintenance?: boolean }>("maintenance_read", { projectId: deployment.id })).maintenance === true;
    let backupId: string | undefined;
    let failure: unknown;
    let pausedHere = false;
    const interrupted = () => {
      log(pausedHere ? "Interrupted. Taking the app out of maintenance." : "Interrupted.");
      void Promise.all(transfers.map((transfer) => client.cancel(transfer.transferId).catch(() => {})))
        .then(() => pausedHere ? client.call("maintenance_set", { projectId: deployment.id, on: false }) : undefined)
        .catch(() => {}).finally(() => process.exit(130));
    };
    process.once("SIGINT", interrupted);
    try {
      if (!paused) {
        await client.call("maintenance_set", { projectId: deployment.id, on: true });
        pausedHere = true;
        log("Put the app in maintenance. It serves a maintenance page and refuses writes until the import ends.");
      }
      const components: Record<string, string> = {};
      for (const component of local.components) {
        const transfer = await uploadFromFile(client, component.file, component, { projectId: project.id, component: component.name }, (begun) => transfers.push(begun));
        components[component.name] = transfer.transferId;
        log(`Uploaded ${component.name} (${bytes(component.size)}).`);
      }
      const visibility = deployment.manifest?.visibility === "public" || deployment.manifest?.visibility === "private" ? deployment.manifest.visibility : project.visibility;
      const manifest = pushManifest({ id: deployment.id, projectId: project.id }, visibility, local.components);
      if (passkeys) {
        manifest.signInMethods = project.signInMethods?.includes("passkey") ? project.signInMethods : ["passkey"];
        manifest.modules = { auth: { on: true }, actions: { on: actionsOn } };
        manifest.signupPolicy = { mode: project.signupPolicy?.mode ?? "closed", allowlist: project.signupPolicy?.allowlist ?? [] };
      }
      const answer = await client.call<{ imported: boolean; backup?: { id: string }; schema?: SchemaChange }>("project_import", {
        projectId: deployment.id, replace: "data", package: { manifest, components },
...(options.confirmSchema ? { confirmSchema: options.confirmSchema } : {}) });
      if (!answer.imported) {
        const change = answer.schema!;
        const [, ...plan] = describeSchemaChange(change);
        for (const line of ["Bringing data/ to the published schema loses data:", ...plan]) log(line);
        throw Error(`Nothing changed, because the published schema would drop what data/ holds. To apply this plan, run push again with --yes --confirm-schema ${change.confirmation}.`);
      }
      backupId = answer.backup!.id;
      log(`Imported. Backup ${backupId} holds the published data as it was before.`);
      const backups = await client.call<{ id: string }[] | { result: { id: string }[] }>("database_execute", { projectId: deployment.id, operation: "list-backups" });
      if (!mcpArray(backups).some((backup) => backup.id === backupId)) throw Error(`The import answered backup ${backupId}, but list-backups does not show it.`);
      const after = actionsOn ? await remoteRows(client, deployment.id) : undefined;
      for (const line of rowsTable(local.tables, after, ["sent", "published"])) log(line);
      const differ = after ? local.tables.filter((table) => after.get(table.name) !== table.rows) : [];
      if (differ.length > 0) log(`Warning: ${differ.map((table) => table.name).join(", ")} ${differ.length === 1 ? "has" : "have"} other row counts than were sent, because the published schema changed them.`);
    } catch (error) {
      failure = error;
    } finally {
      process.off("SIGINT", interrupted);
      for (const transfer of transfers) await client.cancel(transfer.transferId).catch(() => {});
      if (pausedHere) {
        const lifted = await client.call("maintenance_set", { projectId: deployment.id, on: false })
          .then(() => client.call<{ maintenance?: boolean }>("maintenance_read", { projectId: deployment.id }))
          .then((read) => read.maintenance === false, () => false);
        if (lifted) log("Took the app out of maintenance.");
        else log(`Warning: the app is still in maintenance. Take it out with maintenance_set { projectId: "${deployment.id}", on: false } and check with maintenance_read.`);
      }
    }
    if (failure) {
      const message = errorMessage(failure);
      throw Error(backupId ? `${message} Backup ${backupId} holds the published data as it was before; database_execute restore-backup with that backupId brings it back.` : message);
    }
    if (paused) log("The app was in maintenance before push, so it stays there. Take it out with maintenance_set on false when you are ready.");
    return { backupId: backupId!, deploymentId: deployment.id, leftInMaintenance: paused };
  });
}
