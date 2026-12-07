import { expect, test } from "bun:test";
import { mkdtemp, readdir, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { loadToolchain } from "./guest-toolchain";
import manifest from "./guest-toolchain.manifest.json";

test("the toolchain refuses cold offline loads, interrupted loads and downloads with the wrong digest", async () => {
  const cache = await mkdtemp(path.join(tmpdir(), "konae-toolchain-test-"));
  const oldCache = process.env.KONAE_CACHE_DIR;
  const oldFetch = globalThis.fetch;
  let requests = 0;
  try {
    process.env.KONAE_CACHE_DIR = cache;
    globalThis.fetch = Object.assign(async () => {
      requests++;
      return new Response(new Uint8Array(manifest.distro.size));
    }, oldFetch);
    const signal = new AbortController().signal;
    await expect(loadToolchain({ offline: true, signal })).rejects.toThrow("offline toolchain cache needs");
    await expect(loadToolchain({ offline: false, signal: AbortSignal.abort() })).rejects.toMatchObject({ name: "AbortError" });
    expect(requests).toBe(0);
    await expect(loadToolchain({ offline: false, signal })).rejects.toThrow("integrity check failed");
    expect(requests).toBe(1);
    expect(await readdir(path.join(cache, "toolchain"))).toEqual([]);
  } finally {
    globalThis.fetch = oldFetch;
    if (oldCache === undefined) delete process.env.KONAE_CACHE_DIR;
    else process.env.KONAE_CACHE_DIR = oldCache;
    await rm(cache, { force: true, recursive: true });
  }
});
