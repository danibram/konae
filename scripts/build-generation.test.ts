import { afterEach, beforeEach, expect, test } from "bun:test";
import { Database } from "bun:sqlite";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { commitBuildGeneration, readBuildGeneration, recoverBuildProjection, withBuildGeneration } from "./build-generation";

let root: string;
beforeEach(async () => { root = await mkdtemp(path.join(tmpdir(), "konae-generations-")); });
afterEach(async () => { await rm(root, { force: true, recursive: true }); });

function entries(tag: string) {
  return [
    { path: "server/ping.mjs", contents: tag },
    { path: "dist/asset.bin", contents: new Uint8Array([0, 0xff]) }, { path: "dist/index.html", contents: tag }];
}

const file = (relative: string) => path.join(root, relative);
const read = (relative: string) => readFile(file(relative), "utf8");
const sha256 = (bytes: string | Buffer) => createHash("sha256").update(bytes).digest("hex");

test("pins the decoded bytes and orders the inventory by UTF-8 path", async () => {
  expect(await readBuildGeneration(root)).toBeUndefined();
  await recoverBuildProjection(root);
  const input = [...entries("café"), { path: "dist/z", contents: "" }, { path: "dist/ño", contents: "x" }];
  const generation = await commitBuildGeneration(root, input);
  const inventory = [
    { path: "dist/asset.bin", size: 2, sha256: sha256(Buffer.from([0, 255])) },
    { path: "dist/index.html", size: 5, sha256: sha256("café") },
    { path: "dist/z", size: 0, sha256: sha256("") },
    { path: "dist/ño", size: 1, sha256: sha256("x") }, { path: "server/ping.mjs", size: 5, sha256: sha256("café") }];
  expect(generation.inventory).toEqual(inventory);
  expect(generation.artifactDigest).toBe(sha256(JSON.stringify(inventory.map(({ path, sha256, size }) => ({ path, sha256, size })))));
  expect(await readBuildGeneration(root)).toEqual(generation);
  expect(await commitBuildGeneration(root, input.reverse())).toEqual(generation);
  const second = await commitBuildGeneration(root, [{ path: "dist/index.html", contents: "second" }]);
  expect(await readBuildGeneration(root)).toEqual(second);
  await expect(readFile(path.join(generation.directory, "dist/index.html"), "utf8")).rejects.toHaveProperty("code", "ENOENT");
  expect(await Bun.file(file("dist/asset.bin")).exists()).toBe(false);
  await expect(read("server")).rejects.toHaveProperty("code", "ENOENT");
});

test("rebuilds missing and edited projection files from the pinned generation", async () => {
  const built = await commitBuildGeneration(root, entries("A"));
  await writeFile(file("dist/index.html"), "B");
  await writeFile(file("dist/obsolete"), "old");
  await rm(file("server"), { recursive: true });
  expect(await readBuildGeneration(root)).toEqual(built);
  await recoverBuildProjection(root);
  expect(await read("dist/index.html")).toBe("A");
  expect(await read("server/ping.mjs")).toBe("A");
  expect(await Bun.file(file("dist/obsolete")).exists()).toBe(false);
});

for (const damage of ["same size", "extra file", "missing file", "missing generation", "bad pointer"]) {
  test(`rejects a damaged generation on read and recovery: ${damage}`, async () => {
    const built = await commitBuildGeneration(root, entries("A"));
    const target = path.join(built.directory, "dist/index.html");
    switch (damage) {
      case "same size": await writeFile(target, "B"); break;
      case "extra file": await writeFile(path.join(built.directory, "dist/stale.js"), ""); break;
      case "missing file": await rm(target); break;
      case "missing generation": await rm(built.directory, { recursive: true }); break;
      case "bad pointer": await writeFile(file(".konae/builds/current"), "x".repeat(64)); break;
    }
    await expect(readBuildGeneration(root)).rejects.toThrow();
    await expect(recoverBuildProjection(root)).rejects.toThrow();
    expect(await read("dist/index.html")).toBe("A");
    expect(await read("server/ping.mjs")).toBe("A");
  });
}

test("a new commit of the same bytes replaces a damaged generation", async () => {
  const { directory } = await commitBuildGeneration(root, entries("page"));
  await writeFile(path.join(directory, "dist/index.html"), "damaged");
  await expect(readBuildGeneration(root)).rejects.toThrow("Build inventory mismatch");
  await commitBuildGeneration(root, entries("page"));
  expect(await readFile(path.join(directory, "dist/index.html"), "utf8")).toBe("page");
  expect(await read("dist/index.html")).toBe("page");
});

test("refuses a staged file whose reread differs from the submitted bytes", async () => {
  const previous = await commitBuildGeneration(root, entries("A"));
  const broken = Bun.spawn([process.execPath, "-e", `
    import fs from "node:fs/promises";
    import { commitBuildGeneration } from ${JSON.stringify(import.meta.resolve("./build-generation.ts"))};
    const writeFile = fs.writeFile;
    fs.writeFile = (file, bytes, options) => writeFile(file,
      file.endsWith("/generation/dist/index.html") ? "C" : bytes, options);
    await commitBuildGeneration(${JSON.stringify(root)}, [{path:"dist/index.html", contents:"B"}]);
  `], { stderr: "pipe" });
  expect(await broken.exited).not.toBe(0);
  expect(await new Response(broken.stderr).text()).toContain("Build inventory mismatch");
  expect(await readBuildGeneration(root)).toEqual(previous);
  expect(await read("dist/index.html")).toBe("A");
  expect(await read("server/ping.mjs")).toBe("A");
});

test("a failed collection preserves both trees and the pointer", async () => {
  const previous = await commitBuildGeneration(root, entries("A"));
  await expect(commitBuildGeneration(root, [...entries("B"), { path: "dist/index.html", contents: "C" }]))
    .rejects.toHaveProperty("code", "EEXIST");
  expect(await readBuildGeneration(root)).toEqual(previous);
  expect(await read("dist/index.html")).toBe("A");
  expect(await read("server/ping.mjs")).toBe("A");
});

test("cancels a waiting generation without taking over the writer", async () => {
  const previous = await commitBuildGeneration(root, entries("A"));
  const lock = new Database(file(".konae/builds/lock.sqlite"));
  const controller = new AbortController();
  try {
    lock.exec("BEGIN IMMEDIATE");
    const pending = commitBuildGeneration(root, entries("B"), undefined, undefined, controller.signal);
    expect(await Promise.race([pending, Bun.sleep(75).then(() => "waiting")])).toBe("waiting");
    controller.abort();
    await expect(pending).rejects.toHaveProperty("name", "AbortError");
    expect(await read("dist/index.html")).toBe("A");
    expect(await read("server/ping.mjs")).toBe("A");
  } finally { lock.close(); } expect(await readBuildGeneration(root)).toEqual(previous); });

// Pause a real writer after installing dist and before installing server.
function worker(tag: string, mode: "pause" | "throw" | "commit" | "cancel", after = "/projection/dist") {
  return Bun.spawn([process.execPath, "-e", `
    import fs from "node:fs/promises";
    import { commitBuildGeneration } from ${JSON.stringify(import.meta.resolve("./build-generation.ts"))};
    const root = ${JSON.stringify(root)};
    const cancellation = new AbortController();
    const rename = fs.rename;
    fs.rename = async (from, to) => {
      await rename(from, to);
      if (from.endsWith(${JSON.stringify(after)}) && ${JSON.stringify(mode)} !== "commit") {
        if (${JSON.stringify(mode)} === "throw") throw Error("Injected projection failure");
        if (${JSON.stringify(mode)} === "cancel") {
          cancellation.abort(Error("Cancelled during projection"));
          return;
        }
        console.log("paused");
        await new Promise(resolve => setTimeout(resolve, 60000));
      }
    };
    console.log("starting");
    const result = await commitBuildGeneration(root, ${JSON.stringify([
      { path: "dist/index.html", contents: tag }, { path: "server/ping.mjs", contents: tag },
    ])}, undefined, undefined, cancellation.signal);
    console.log(result.artifactDigest);
  `], { stdout: "pipe", stderr: "pipe" });
}

test.each([
  { mode: "throw" as const, message: "Injected projection failure" },
  { mode: "cancel" as const, message: "Cancelled during projection" },
])("projection rollback restores both trees on $mode", async ({ mode, message }) => {
  const previous = await commitBuildGeneration(root, entries("A"));
  const broken = worker("B", mode);
  expect(await broken.exited).not.toBe(0);
  expect(await new Response(broken.stderr).text()).toContain(message);
  expect(await readBuildGeneration(root)).toEqual(previous);
  expect(await read("dist/index.html")).toBe("A");
  expect(await read("server/ping.mjs")).toBe("A");
});

async function waitForLine(stdout: ReadableStream<Uint8Array>, line: string) {
  const reader = stdout.getReader();
  let output = "";
  try {
    while (!output.split("\n").includes(line)) {
      const { value, done } = await reader.read();
      if (done) throw Error(`Writer exited before "${line}": ${output}`);
      output += new TextDecoder().decode(value);
    }
  } finally {
    reader.releaseLock();
  }
}

test("recovers a killed first writer and restores the pre-build folder", async () => {
  await mkdir(file("server"));
  await writeFile(file("server/legacy"), "original");
  const broken = worker("B", "pause");
  try {
    await waitForLine(broken.stdout, "paused");
    expect(await read("dist/index.html")).toBe("B");
    expect(await readBuildGeneration(root)).toBeUndefined();
  } finally {
    broken.kill("SIGKILL");
    await broken.exited;
  }
  await recoverBuildProjection(root);
  expect(await readBuildGeneration(root)).toBeUndefined();
  await expect(read("dist")).rejects.toHaveProperty("code", "ENOENT");
  expect(await read("server/legacy")).toBe("original");
});

test("serializes processes while readers keep the old generation until the pointer changes", async () => {
  const previous = await commitBuildGeneration(root, entries("A"));
  const stalled = worker("B", "pause");
  try {
    await waitForLine(stalled.stdout, "paused");
    const next = worker("C", "commit");
    try {
      await waitForLine(next.stdout, "starting");
      const outcome = await Promise.race([next.exited, Bun.sleep(150).then(() => "waiting")]);
      expect(outcome).toBe("waiting");
      expect(await readBuildGeneration(root)).toEqual(previous);
      expect(await read("dist/index.html")).toBe("B");
      expect(await read("server/ping.mjs")).toBe("A");
      stalled.kill("SIGKILL");
      expect(await next.exited).toBe(0);
      const current = await readBuildGeneration(root);
      expect(current?.inventory.find(entry => entry.path === "server/ping.mjs")?.sha256).toBe(sha256("C"));
      expect(await read("dist/index.html")).toBe("C");
      expect(await read("server/ping.mjs")).toBe("C");
      await expect(readFile(path.join(previous.directory, "dist/index.html"), "utf8")).rejects.toHaveProperty("code", "ENOENT");
    } finally { next.kill(); await next.exited; } } finally { stalled.kill(); await stalled.exited; } });

test("rolls back an interrupted first projection before calling the legacy reader", async () => {
  await mkdir(file("dist"));
  await mkdir(file("server"));
  await writeFile(file("dist/index.html"), "legacy page");
  await writeFile(file("server/ping.mjs"), "legacy handler");
  const broken = worker("new", "pause");
  try {
    await waitForLine(broken.stdout, "paused");
    const snapshot = readBuildGeneration(root, async () => [ await read("dist/index.html"), await read("server/ping.mjs")]);
    try {
      expect(await Promise.race([snapshot, Bun.sleep(150).then(() => "waiting")])).toBe("waiting");
    } finally {
      broken.kill("SIGKILL");
    }
    expect(await snapshot).toEqual(["legacy page", "legacy handler"]);
  } finally { broken.kill("SIGKILL"); await broken.exited; } });

test("holds the first commit until a legacy reader has read both trees", async () => {
  await mkdir(file("dist"));
  await mkdir(file("server"));
  await writeFile(file("dist/index.html"), "legacy page");
  await writeFile(file("server/ping.mjs"), "legacy handler");
  let next: ReturnType<typeof worker> | undefined;
  try {
    const snapshot = await readBuildGeneration(root, async () => {
      const page = await read("dist/index.html");
      next = worker("new", "commit");
      await waitForLine(next.stdout, "starting");
      expect(await Promise.race([next.exited, Bun.sleep(150).then(() => "waiting")])).toBe("waiting");
      return [page, await read("server/ping.mjs")];
    });
    expect(snapshot).toEqual(["legacy page", "legacy handler"]);
    expect(await next?.exited).toBe(0);
    const current = await readBuildGeneration(root);
    expect(await readBuildGeneration(root, async () => {
      throw Error("A pinned reader should skip the legacy folders");
    })).toEqual(current);
  } finally { next?.kill(); await next?.exited; } });

test("retains a commit when its writer dies just after replacing the pointer", async () => {
  await commitBuildGeneration(root, entries("A"));
  const broken = worker("B", "pause", "/pending/next");
  try {
    await waitForLine(broken.stdout, "paused");
    expect(await read("dist/index.html")).toBe("B");
    expect(await read("server/ping.mjs")).toBe("B");
  } finally {
    broken.kill("SIGKILL");
    await broken.exited;
  }
  const current = await readBuildGeneration(root);
  expect(current?.inventory.find(entry => entry.path === "server/ping.mjs")?.sha256).toBe(sha256("B"));
  await recoverBuildProjection(root);
  expect(await readBuildGeneration(root)).toEqual(current);
  expect(await read("dist/index.html")).toBe("B");
  expect(await read("server/ping.mjs")).toBe("B");
});

test("each concurrent commit returns its own verified inventory and retains only the current bytes", async () => {
  const versions = ["one", "two", "three", "four"];
  const receipts = await Promise.all(versions.map(tag => commitBuildGeneration(root, entries(tag))));
  for (const [i, receipt] of receipts.entries()) {
    expect(receipt.inventory.find(item => item.path === "dist/index.html")?.sha256).toBe(sha256(versions[i]));
    expect(receipt.inventory.find(item => item.path === "server/ping.mjs")?.sha256).toBe(sha256(versions[i]));
  }
  expect((await readdir(file(".konae/builds"))).filter(name => /^[a-f0-9]{64}$/.test(name))).toHaveLength(1);
  const last = await read("dist/index.html");
  expect(await read("server/ping.mjs")).toBe(last);
  expect(await readBuildGeneration(root)).toEqual(receipts[versions.indexOf(last)]);
});


test("lets an export finish reading both trees before pruning the previous production generation", async () => {
  const prior = await commitBuildGeneration(root, entries("A"));
  const entered = Promise.withResolvers<void>();
  const finish = Promise.withResolvers<void>();
  const snapshot = withBuildGeneration(root, "production", async generation => {
    if (!generation) throw Error("Missing generation.");
    const page = await readFile(path.join(generation.directory, "dist/index.html"), "utf8");
    entered.resolve();
    await finish.promise;
    return [page, await readFile(path.join(generation.directory, "server/ping.mjs"), "utf8")];
  });
  await entered.promise;
  const next = worker("B", "commit");
  try {
    await waitForLine(next.stdout, "starting");
    expect(await Promise.race([next.exited, Bun.sleep(150).then(() => "waiting")])).toBe("waiting");
    finish.resolve();
    expect(await snapshot).toEqual(["A", "A"]);
    expect(await next.exited).toBe(0);
    await expect(readFile(path.join(prior.directory, "dist/index.html"), "utf8")).rejects.toHaveProperty("code", "ENOENT");
  } finally { finish.resolve(); next.kill(); await next.exited; } });
