import { createHash } from "node:crypto";
import fs from "node:fs/promises";
import path from "node:path";
import { setTimeout as delay } from "node:timers/promises";
import { capturePublishedBuild, type ReleasedBuild } from "./published-build";
import { releasedBuildIdentity } from "./folder-build-candidate";
import type { FolderEntry } from "../src/lib/app-folder";
import { isRelativePath } from "../src/lib/relative-path";

type InventoryEntry = { path: string; sha256: string; size: number };
export type BuildMode = "production" | "development";
export type BuildProvenance = { candidateDigest: string; mode: BuildMode; configDigest?: string; externalInputs?: true;
  /** Identifies the sources and the guest toolchain of a build made in the guest. */
  inputDigest?: string;
};
type Receipt = { artifactDigest: string; provenance?: BuildProvenance };
type BuildPointers = {
  version: 1;
  active?: BuildMode;
  production?: Receipt;
  development?: Receipt;
  released?: { settingsDigest: string; artifactDigest: string };
};
export type BuildGeneration = Receipt & { directory: string; inventory: InventoryEntry[] };

const trees = ["dist", "server"] as const;
const digestPattern = /^[a-f0-9]{64}$/;

function hasCode(error: unknown, code: string) {
  return error instanceof Error && "code" in error && error.code === code;
}

async function statIfPresent(file: string) {
  try {
    return await fs.lstat(file);
  } catch (error) {
    if (!hasCode(error, "ENOENT")) throw error;
  }
}

async function checkDirectory(directory: string, create: boolean) {
  if (create) await fs.mkdir(directory, { recursive: true, mode: 0o700 });
  const stat = await statIfPresent(directory);
  if (stat && !stat.isDirectory()) throw Error(`Expected a build directory at ${directory}`);
  return !!stat;
}

function storeDirectory(root: string, create: true): Promise<string>;
function storeDirectory(root: string, create: false): Promise<string | undefined>;
async function storeDirectory(root: string, create: boolean) {
  const konae = path.resolve(root, ".konae");
  const store = path.join(konae, "builds");
  if (await checkDirectory(konae, create) && await checkDirectory(store, create)) return store;
  if (create) throw Error(`Missing build store in ${root}`);
}

async function withWriter<T>(store: string, run: () => Promise<T>, signal?: AbortSignal): Promise<T> {
  const driverName = process.versions.bun ? "bun:sqlite" : "node:sqlite";
  const driver = await import(driverName);
  const lock = path.join(store, "lock.sqlite");
  const lockStat = await statIfPresent(lock);
  if (lockStat && !lockStat.isFile()) throw Error(`Expected a regular lock file at ${lock}`);
  const db: Pick<import("node:sqlite").DatabaseSync, "exec" | "close"> = process.versions.bun
    ? new driver.Database(lock, { create: true }) : new driver.DatabaseSync(lock);
  const deadline = Date.now() + 30_000;
  try {
    db.exec("PRAGMA busy_timeout = 0");
    for (;;) {
      signal?.throwIfAborted();
      try {
        db.exec("BEGIN IMMEDIATE");
        break;
      } catch (error) {
        const busy = hasCode(error, "SQLITE_BUSY") ||
          (hasCode(error, "ERR_SQLITE_ERROR") && error instanceof Error && "errcode" in error && error.errcode === 5);
        if (!busy || Date.now() >= deadline) throw error;
        await delay(25, undefined, { signal });
      }
    }
    return await run();
  } finally {
    db.close();
  }
}

function checkPath(file: string) {
  if (!(file.startsWith("dist/") || file.startsWith("server/")) || !isRelativePath(file)
      || /[:\0]/.test(file) || Buffer.from(file).toString() !== file) {
    throw Error(`Invalid build artifact path ${JSON.stringify(file)}`);
  }
}

function hash(bytes: string | Uint8Array) {
  return createHash("sha256").update(bytes).digest("hex");
}

function inventoryDigest(inventory: InventoryEntry[]) {
  inventory.sort((a, b) => Buffer.compare(Buffer.from(a.path), Buffer.from(b.path)));
  return hash(JSON.stringify(inventory));
}

async function verify(directory: string, digest: string): Promise<BuildGeneration> {
  const inventory: InventoryEntry[] = [];
  if (!await checkDirectory(directory, false)) throw Error(`Missing build generation ${directory}`);
  async function visit(relative: string) {
    const children = await fs.readdir(path.join(directory, relative), { withFileTypes: true });
    if (relative && !children.length) throw Error(`Unexpected empty build directory ${relative}`);
    for (const child of children) {
      const file = relative ? `${relative}/${child.name}` : child.name;
      if (!relative && (file !== "dist" && file !== "server" || !child.isDirectory())) {
        throw Error(`Unexpected build entry ${file}`);
      }
      if (relative) checkPath(file);
      if (child.isDirectory()) await visit(file);
      else if (child.isFile()) {
        const bytes = await fs.readFile(path.join(directory, file));
        inventory.push({ path: file, sha256: hash(bytes), size: bytes.length });
      } else throw Error(`Expected a regular build file at ${file}`);
    }
  }
  await visit("");
  if (inventoryDigest(inventory) !== digest) {
    const previousFormat = inventory.map(({ path, size, sha256 }) => ({ path, size, sha256 }));
    if (hash(JSON.stringify(previousFormat)) !== digest) throw Error(`Build inventory mismatch in ${directory}`);
    return { directory, inventory: previousFormat, artifactDigest: digest };
  }
  return { directory, inventory, artifactDigest: digest };
}

async function readPointers(store: string): Promise<BuildPointers> {
  const pointer = path.join(store, "current");
  const stat = await statIfPresent(pointer);
  if (!stat) return { version: 1 };
  if (!stat.isFile() || stat.size > 4096) throw Error(`Invalid build pointer at ${pointer}`);
  const raw = await fs.readFile(pointer, "utf8");
  if (digestPattern.test(raw)) return { version: 1, active: "production", production: { artifactDigest: raw } };
  const state: BuildPointers = JSON.parse(raw);
  if (!state || state.version !== 1 || (state.active !== "production" && state.active !== "development") || !state[state.active]) {
    throw Error(`Invalid build pointer at ${pointer}`);
  }
  for (const mode of ["production", "development"] as const) {
    const receipt = state[mode];
    if (receipt !== undefined && (!validDigest(receipt?.artifactDigest) ||
        (receipt.provenance !== undefined && (!validDigest(receipt.provenance?.candidateDigest) || receipt.provenance.mode !== mode ||
          (receipt.provenance.configDigest !== undefined && !validDigest(receipt.provenance.configDigest)) ||
          (receipt.provenance.inputDigest !== undefined && !validDigest(receipt.provenance.inputDigest)) ||
          (receipt.provenance.externalInputs !== undefined && receipt.provenance.externalInputs !== true))))) {
      throw Error(`Invalid build pointer at ${pointer}`);
    }
  }
  if (state.released !== undefined && (!validDigest(state.released?.artifactDigest) || !validDigest(state.released?.settingsDigest))) {
    throw Error(`Invalid build pointer at ${pointer}`);
  }
  return state;
}

function validDigest(value: unknown): value is string {
  return typeof value === "string" && digestPattern.test(value);
}

async function generationFor(store: string, receipt: Receipt | undefined) {
  if (!receipt) return;
  return { ...await verify(path.join(store, receipt.artifactDigest), receipt.artifactDigest), ...receipt };
}

/** Reports the active projection for diagnostics. Artifact readers use withBuildGeneration. */
export function readBuildGeneration(root: string): Promise<BuildGeneration | undefined>;
/** If there is no generation, runs a read-only legacy reader under the writer lock. */
export function readBuildGeneration<T>(root: string, readLegacy: () => Promise<T>): Promise<BuildGeneration | T>;
export async function readBuildGeneration<T>(root: string, readLegacy?: () => Promise<T>) {
  if (readLegacy) return withBuildGeneration(root, "active", async (generation) => generation ?? await readLegacy());
  const store = await storeDirectory(root, false);
  if (!store) return;
  const state = await readPointers(store);
  return generationFor(store, state.active ? state[state.active] : undefined);
}

type Selection = "active" | BuildMode | { released: string };

export async function withBuildGeneration<T>(
  root: string,
  selection: Selection,
  read: (generation: BuildGeneration | undefined, hasProjection: boolean) => Promise<T>,
): Promise<T> {
  const store = await storeDirectory(root, true);
  return withWriter(store, async () => {
    await settlePending(root, path.join(store, "pending"));
    const state = await readPointers(store);
    const receipt = typeof selection === "object"
      ? (state.released?.settingsDigest === selection.released ? state.released : undefined)
      : selection === "active" ? (state.active ? state[state.active] : undefined) : state[selection];
    return read(await generationFor(store, receipt), state.active !== undefined);
  });
}

async function remove(file: string) {
  await fs.rm(file, { recursive: true, force: true });
}

// Renaming pending/next to current commits both trees. While next exists,
// the backups and absence markers describe how to undo each completed rename.
async function settlePending(root: string, pending: string) {
  if (!await checkDirectory(pending, false)) return;
  if (await statIfPresent(path.join(pending, "next"))) {
    for (const tree of trees) {
      const target = path.join(root, tree);
      const backup = path.join(pending, `old-${tree}`);
      if (await statIfPresent(backup)) {
        await remove(target);
        await fs.rename(backup, target);
      } else if (await statIfPresent(path.join(pending, `absent-${tree}`))) {
        await remove(target);
      }
    }
    await fs.unlink(path.join(pending, "next"));
  }
  await remove(pending);
}

async function saveTree(root: string, pending: string, tree: typeof trees[number]) {
  const target = path.join(root, tree);
  if (await statIfPresent(target)) await fs.rename(target, path.join(pending, `old-${tree}`));
  else await fs.writeFile(path.join(pending, `absent-${tree}`), "");
}

async function installProjection(root: string, store: string, pending: string, generation: BuildGeneration, pointers: BuildPointers, signal?: AbortSignal) {
  const copy = path.join(pending, "projection");
  await fs.cp(generation.directory, copy, { recursive: true });
  await verify(copy, generation.artifactDigest);
  signal?.throwIfAborted();
  await fs.writeFile(path.join(pending, "next"), JSON.stringify(pointers), { flag: "wx" });
  for (const tree of trees) {
    const target = path.join(root, tree);
    await saveTree(root, pending, tree);
    const source = path.join(copy, tree);
    if (await statIfPresent(source)) await fs.rename(source, target);
  }
  signal?.throwIfAborted();
  await fs.rename(path.join(pending, "next"), path.join(store, "current"));
}

async function prepareGeneration(store: string, pending: string, entries: FolderEntry[]) {
  const staged = path.join(pending, "generation");
  await fs.mkdir(staged);
  const inventory: InventoryEntry[] = [];
  for (const entry of entries) {
    checkPath(entry.path);
    const bytes = typeof entry.contents === "string" ? Buffer.from(entry.contents, "utf8") : Buffer.from(entry.contents);
    inventory.push({ path: entry.path, sha256: hash(bytes), size: bytes.length });
    const target = path.join(staged, entry.path);
    await fs.mkdir(path.dirname(target), { recursive: true });
    await fs.writeFile(target, bytes, { flag: "wx" });
  }
  const digest = inventoryDigest(inventory);
  await verify(staged, digest);
  const directory = path.join(store, digest);
  if (await statIfPresent(directory)) {
    const intact = await verify(directory, digest).catch(() => undefined);
    if (intact) {
      await remove(staged);
      return intact;
    }
    await remove(directory);
  }
  await fs.rename(staged, directory);
  return { directory, inventory, artifactDigest: digest };
}

async function prune(store: string, pointers: BuildPointers) {
  const keep = [pointers.production, pointers.development, pointers.released].map(receipt => receipt?.artifactDigest);
  for (const file of await fs.readdir(store)) {
    if (validDigest(file) && !keep.includes(file)) await remove(path.join(store, file));
  }
}

async function install(
  root: string,
  store: string,
  pending: string,
  pointers: BuildPointers,
  entries: FolderEntry[],
  provenance?: BuildProvenance,
  signal?: AbortSignal) { const generation = await prepareGeneration(store, pending, entries);
  const mode = provenance?.mode ?? "production";
  const receipt = { artifactDigest: generation.artifactDigest, ...(provenance ? { provenance } : {}) };
  const next = { ...pointers, active: mode, [mode]: receipt };
  await installProjection(root, store, pending, generation, next, signal);
  // After the pointer changes, the next writer can finish deleting backups.
  await remove(pending).catch(() => {});
  await prune(store, next).catch(() => {});
  return { ...generation, ...receipt };
}

async function writeGeneration<T>(
  root: string,
  run: (store: string, pending: string, pointers: BuildPointers) => Promise<T>,
  signal?: AbortSignal) { const store = await storeDirectory(root, true);
  return withWriter(store, async () => {
    const pending = path.join(store, "pending");
    await settlePending(root, pending);
    const pointers = await readPointers(store);
    await prune(store, pointers);
    signal?.throwIfAborted();
    await fs.mkdir(pending);
    try {
      return await run(store, pending, pointers);
    } catch (error) {
      await settlePending(root, pending);
      await prune(store, pointers).catch(() => {});
      throw error;
    }
  }, signal);
}

async function preserveReleased(root: string, store: string, pending: string, pointers: BuildPointers, released?: ReleasedBuild) {
  if (!released) return pointers;
  const settingsDigest = releasedBuildIdentity(released);
  if (pointers.released?.settingsDigest === settingsDigest) return pointers;
  const entries = await capturePublishedBuild(root, released, !pointers.active);
  if (!entries) return pointers;
  const { artifactDigest } = await prepareGeneration(store, pending, entries);
  return { ...pointers, released: { settingsDigest, artifactDigest } };
}

/** Accepts semantically verified files under dist/ and server/. Hashes compact JSON of the UTF-8-sorted inventory. */
export function commitBuildGeneration(root: string, entries: FolderEntry[], provenance?: BuildProvenance, released?: ReleasedBuild, signal?: AbortSignal): Promise<BuildGeneration> {
  return writeGeneration(root, async (store, pending, pointers) =>
    install(root, store, pending, await preserveReleased(root, store, pending, pointers, released), entries, provenance, signal), signal);
}

/** Restores the compatibility copies under the writer lock. Artifact readers share the same lock. */
export async function recoverBuildProjection(root: string): Promise<void> {
  if (!await storeDirectory(root, false)) return;
  await writeGeneration(root, async (store, pending, pointers) => {
    const generation = await generationFor(store, pointers.active ? pointers[pointers.active] : undefined);
    if (generation) await installProjection(root, store, pending, generation, pointers);
    await remove(pending);
  });
}

export async function commitLegacyBuild<T extends { entries: FolderEntry[] }>(
  root: string,
  run: () => Promise<T>,
  provenance?: BuildProvenance,
  released?: ReleasedBuild,
): Promise<T> {
  return writeGeneration(root, async (store, pending, pointers) => {
    const kept = await preserveReleased(root, store, pending, pointers, released);
    let result: T;
    try {
      await fs.writeFile(path.join(pending, "next"), "", { flag: "wx" });
      for (const tree of trees) await saveTree(root, pending, tree);
      result = await run();
    } finally {
      await settlePending(root, pending);
    }
    await fs.mkdir(pending);
    await install(root, store, pending, kept, result.entries, provenance);
    return result;
  });
}
