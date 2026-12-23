import { createHash, randomUUID } from "node:crypto";
import { mkdir, readFile, rename, rm, stat, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import path from "node:path";
import kernelFile from "unkernel/unkernel.wasm" with { type: "file" };
import manifest from "./guest-toolchain.manifest.json";
import { guestMemoryMiB, guestPids } from "./guest-exec";
import { packTools } from "./guest-toolchain.archive";

type Resource = { size: number; sha256: string };
type Remote = Resource & { url: string };
type Options = { offline: boolean; signal: AbortSignal; profile?: "bun" | "npm" | "custom" | "edit" };
const sha256 = (data: Uint8Array | string) => createHash("sha256").update(data).digest("hex");

const embedded = (globalThis as typeof globalThis & {
  __KONAE_GUEST_RECIPE__?: Resource & { file: string };
}).__KONAE_GUEST_RECIPE__;

async function sourceRecipe() {
  const { bundleGuestRecipe } = await import("./guest-toolchain.resources");
  return bundleGuestRecipe(path.resolve(import.meta.dirname, ".."));
}

const source = embedded ? undefined : await sourceRecipe();
const recipeResource: Resource = embedded
  ? { size: embedded.size, sha256: embedded.sha256 }
  : { size: source!.length, sha256: sha256(source!) };

export const buildProfile = {
  mode: "production",
  installPolicy: { installer: "bun", registry: "https://registry.npmjs.org", offlineHooks: true },
  recipeVersion: "4",
  tools: {
    bun: manifest.bunBinary.sha256,
    npmTools: manifest.npmTools.sha256,
    node: manifest.archives.node.sha256,
    npm: manifest.archives.node.sha256,
    typescript: manifest.archives.typescript.sha256,
    esbuild: manifest.archives.esbuild.sha256,
    esbuildBinary: manifest.archives["esbuild-linux-arm64"].sha256,
    guestTools: manifest.tools.sha256,
    kernel: manifest.kernel.sha256,
    recipe: recipeResource.sha256,
  },
  imageDigest: manifest.distro.sha256,
  architecture: "arm64", libc: "glibc", limits: { memoryMiB: guestMemoryMiB, pids: guestPids } } as const;

export const toolchainDigest = sha256(JSON.stringify({ manifest, recipe: recipeResource, buildProfile }));

async function download(resource: Remote, { offline, signal }: Options) {
  if (offline) throw Error(`The offline toolchain cache needs ${resource.url} with SHA-256 ${resource.sha256}.`);
  const response = await fetch(resource.url, { signal });
  if (!response.ok || !response.body) throw Error(`Cannot fetch ${resource.url} (HTTP ${response.status}).`);
  const bytes = new Uint8Array(resource.size);
  let offset = 0;
  for await (const chunk of response.body) {
    if (chunk.length > bytes.length - offset) throw Error(`Toolchain download exceeds ${resource.size} bytes: ${resource.url}`);
    bytes.set(chunk, offset);
    offset += chunk.length;
  }
  if (offset !== bytes.length) throw Error(`Incomplete toolchain download: ${resource.url}`);
  return bytes;
}

export async function loadToolchain(options: Options) {
  const { signal } = options;
  signal.throwIfAborted();
  const base = process.env.KONAE_CACHE_DIR ?? path.join(process.env.XDG_CACHE_HOME ?? path.join(homedir(), ".cache"), "konae");
  const directory = path.resolve(base, "toolchain");
  await mkdir(directory, { recursive: true, mode: 0o700 });
  const location = (resource: Resource) => path.join(directory, resource.sha256);
  async function cached(resource: Resource, produce: () => Promise<Uint8Array>) {
    signal.throwIfAborted();
    const target = location(resource);
    try {
      if ((await stat(target)).size === resource.size) {
        const bytes = await readFile(target, { signal });
        if (sha256(bytes) === resource.sha256) return bytes;
      }
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error;
    }
    const bytes = await produce();
    signal.throwIfAborted();
    if (bytes.length !== resource.size || sha256(bytes) !== resource.sha256) {
      throw Error(`Toolchain integrity check failed for SHA-256 ${resource.sha256}.`);
    }
    const temp = target + "." + randomUUID();
    try {
      await writeFile(temp, bytes, { signal, flag: "wx", mode: 0o600 });
      signal.throwIfAborted();
      await rename(temp, target);
    } finally {
      await rm(temp, { force: true });
    }
    return bytes;
  }

  const remote = (resource: Remote) => cached(resource, () => download(resource, options));
  await remote(manifest.distro);
  const bun = options.profile === "edit" ? undefined : await cached(manifest.bunBinary, async () => {
    const files = await new Bun.Archive(await remote(manifest.bun)).files();
    const executable = files.get("package/bin/bun");
    if (!executable) throw Error("The Bun archive is missing package/bin/bun.");
    return executable.bytes();
  });
  const archives = { npm: manifest.npmTools, custom: manifest.tools };
  const load = (profile: keyof typeof archives) => cached(archives[profile], () =>
    packTools(name => remote(manifest.archives[name]), signal, profile));
  if (!options.profile) await load("npm");
  const profile = options.profile === "edit" ? "npm" : options.profile ?? "custom";
  const tools = profile === "bun" ? undefined : await load(profile);
  const recipe = source ?? await readFile(embedded!.file, { signal });
  for (const [bytes, resource] of [[recipe, recipeResource], [await readFile(kernelFile, { signal }), manifest.kernel]] as const) {
    if (bytes.length !== resource.size || sha256(bytes) !== resource.sha256) {
      throw Error(`Embedded toolchain integrity check failed for SHA-256 ${resource.sha256}.`);
    }
  }
  return { distro: location(manifest.distro), tools, bun, recipe, toolchainDigest };
}
