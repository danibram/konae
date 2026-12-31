import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { deflateSync } from "node:zlib";
import { readAppFolder, sourcesPayload } from "../src/lib/import-folder";
import { checkPackageManifest } from "../src/lib/portable-package";
import { McpClient, cancelTransfers, withProjectExport, type Transfer } from "../src/mcp/client";
import { readRelease } from "../src/deployments/release";
import type { UsageSummary } from "../src/lib/usage";
import type { SignupPolicy } from "../src/lib/app-folder";

export const repo = path.resolve(import.meta.dir, "..");
export const kernelBinary = path.join(repo, "kernel-rs/target/debug/konae");

export function spawnCli(args: string[], env?: NodeJS.ProcessEnv) {
  return Bun.spawn(["bun", "run", path.join(repo, "scripts/konae.ts"), ...args], { cwd: repo, stdout: "pipe", stderr: "pipe", env });
}

export function runCli(args: string[], env?: NodeJS.ProcessEnv) {
  const child = spawnCli(args, env);
  return Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
}

export function runCliWithoutKonaeEnv(args: string[], overrides: NodeJS.ProcessEnv = {}) {
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith("KONAE_")));
  return runCli(args, { ...env, ...overrides });
}

export async function buildKernel() {
  const build = Bun.spawn(["cargo", "build", "--locked", "--offline", "--manifest-path", "kernel-rs/Cargo.toml"], {
    cwd: repo, stdout: "ignore", stderr: "inherit",
  });
  assert.equal(await build.exited, 0, "The Kernel must compile.");
}

export function kernelEnvironment(url: string, dataDir: string, setupKey: string, overrides: NodeJS.ProcessEnv = {}) {
  const inherited = Object.fromEntries(Object.entries(process.env)
    .filter(([name]) => !name.startsWith("KONAE_") && !name.startsWith("VITE_")));
  return {
    ...inherited,
    KONAE_BIND: "127.0.0.1",
    KONAE_KERNEL_PORT: new URL(url).port,
    KONAE_PUBLIC_ORIGIN: url,
    KONAE_HOST_SUFFIX: "localhost",
    KONAE_DATA_DIR: dataDir,
    KONAE_SETUP_KEY: setupKey,
    KONAE_TRUSTED_PROXIES: "127.0.0.1",
    KONAE_MAIL_TRANSPORT: "development",
    ...overrides,
  };
}

export function spawnKernel(url: string, dataDir: string, setupKey: string, overrides?: NodeJS.ProcessEnv, binary = kernelBinary) {
  return Bun.spawn([binary], { cwd: repo, env: kernelEnvironment(url, dataDir, setupKey, overrides), stdout: "pipe", stderr: "inherit" });
}

export async function waitForKernel(kernel: ReturnType<typeof spawnKernel>, url: string, attempts: number, name?: string) {
  const port = new URL(url).port;
  const stopped = name ? `Kernel ${name} stopped before startup. Is port ${port} free?` : "The Kernel stopped before startup. Is the port taken?";
  const deadline = AbortSignal.timeout(attempts * 100);
  const marker = `Konae listening on ${port}\n`;
  const decoder = new TextDecoder();
  let output = "";
  let listening = false;
  const drain = kernel.stdout.pipeTo(new WritableStream<Uint8Array>({
    write(bytes) {
      if (listening) return;
      output += decoder.decode(bytes, { stream: true });
      listening = output.includes(marker);
    },
  }));
  let streamError: unknown;
  drain.catch(error => { streamError = error; });
  try {
    while (!deadline.aborted) {
      if (streamError) throw streamError;
      assert.equal(kernel.exitCode, null, stopped);
      if (listening) {
        const response = await fetch(`${url}/_konae/health`, { signal: deadline });
        if (response.ok) return;
      }
      await Bun.sleep(100);
    }
    assert.fail(`Kernel did not start on port ${port}.`);
  } catch (error) {
    if (kernel.exitCode === null) kernel.kill();
    await kernel.exited;
    throw error;
  }
}

export function clientWithHeaders(endpoint: string, headers: Record<string, string>, address?: () => string) {
  return new McpClient(endpoint, { fetch: (input, init) => {
    const merged = new Headers(init?.headers);
    for (const [name, value] of Object.entries(headers)) merged.set(name, value);
    if (address) merged.set("x-forwarded-for", address());
    return fetch(input, { ...init, headers: merged });
  } });
}

export async function ownerSession(url: string, email: string, password: string, setupKey?: string, address?: string) {
  const action = setupKey === undefined ? "login" : "signup";
  const response = await fetch(`${url}/_konae/owner/${action}`, {
    method: "POST",
    headers: { "content-type": "application/json", ...(address ? { "x-forwarded-for": address } : {}) },
    body: JSON.stringify({ email, password, setupKey }),
    signal: AbortSignal.timeout(15_000),
  });
  assert.equal(response.status, 200, await response.clone().text());
  const cookie = response.headers.get("set-cookie");
  assert(cookie, `Owner ${action} did not return a session.`);
  return cookie.split(";")[0];
}

export type Deployment = { projectId: string; id: string; hostname: string; url: string };

export async function publishTransfer(owner: Pick<McpClient, "call">, projectId: string, transferId: string) {
  const { sourcesRevision } = await owner.call<{ sourcesRevision: number }>("project_inspect", { projectId });
  const plan = await owner.call<{ planId: string; applied?: boolean; receipt?: Deployment }>("release_plan", { transferId, observedSourcesRevision: sourcesRevision });
  const { planId } = plan;
  let applyError: unknown;
  try {
    await owner.call("release_apply", { planId });
  } catch (error) {
    applyError = error;
  }
  const confirmed = await readRelease<Deployment>(owner, { projectId, planId });
  if (!confirmed) throw applyError ?? Error(`No confirmed receipt for release plan ${planId}.`);
  return { plan, ...confirmed };
}

export async function publishFixture(owner: Pick<McpClient, "call">, projectId: string, transferId: string) {
  const { receipt } = await publishTransfer(owner, projectId, transferId);
  return receipt;
}

export function exportFixture(owner: McpClient, projectId: string) {
  return withProjectExport(owner, projectId, async exported => {
    const manifest = checkPackageManifest(exported.manifest);
    const folder = readAppFolder(await owner.download(exported.folder, undefined, { appFolder: true }));
    const bytes: Record<string, Uint8Array> = {};
    for (const { name } of manifest.contents) bytes[name] = await owner.download(exported.downloads[name]);
    return { manifest, folder, bytes };
  });
}

export async function importFixture(
  owner: McpClient,
  target: { id: string; name: string; slug: string },
  { manifest, folder, bytes }: Awaited<ReturnType<typeof exportFixture>>,
) {
  const transfers: Transfer[] = [];
  const components: Record<string, string> = {};
  const { visibility, modules, signupPolicy } = folder.settings;
  const release = sourcesPayload(folder, target, visibility);
  try {
    for (const { name } of manifest.contents) {
      const transfer = await owner.upload(bytes[name], target.id, name);
      transfers.push(transfer);
      components[name] = transfer.transferId;
    }
    const payload = {
      ...release, initialModules: modules, initialSignupPolicy: signupPolicy,
      initialPackage: { manifest, components },
    };
    const upload = await owner.upload(new TextEncoder().encode(JSON.stringify(payload)), target.id);
    transfers.push(upload);
    return await publishFixture(owner, target.id, upload.transferId);
  } finally {
    await cancelTransfers(owner, transfers);
  }
}

export async function readUsage(owner: Pick<McpClient, "call">, range: { projectId: string; from: string; to: string }) {
  const { usage } = await owner.call<UsageSummary>("usage_summary", range);
  return usage;
}

export async function setSignupPolicy(owner: Pick<McpClient, "call">, projectId: string, policy: SignupPolicy) {
  const { can } = await owner.call<{ can: { read: boolean; manage_users: boolean } }>("session_inspect", {});
  assert(can.read && can.manage_users, "Changing and checking signup needs read and manage_users.");
  const readAuth = async () => {
    const { modules } = await owner.call<{ modules: { auth: { state: { signupPolicy: SignupPolicy } } } }>("modules_read", { projectId });
    return modules.auth.state;
  };
  const expected = await readAuth();
  const signupPolicy = {
    mode: policy.mode,
    allowlist: policy.mode === "allowlist" ? policy.allowlist ?? [] : [],
    passkeys: policy.passkeys ?? expected.signupPolicy?.passkeys,
  };
  const { state } = await owner.call<{ state: { signupPolicy: SignupPolicy } }>("module_set", {
    projectId, module: "auth", options: { signupPolicy }, expected,
  });
  const saved = (await readAuth()).signupPolicy;
  assert.equal(saved.mode, signupPolicy.mode);
  assert.deepEqual(saved, state.signupPolicy);
  return saved;
}

export async function readMailbox(file: string): Promise<{ to: string; purpose: string; link: string }[]> {
  const text = await readFile(file, "utf8").catch(() => "");
  return text.split("\n").filter(Boolean).map(line => JSON.parse(line));
}

function crc32(bytes: Uint8Array) {
  let crc = 0xffffffff;
  for (const byte of bytes) {
    crc ^= byte;
    for (let bit = 0; bit < 8; bit++) crc = crc & 1 ? 0xedb88320 ^ (crc >>> 1) : crc >>> 1;
  }
  return (crc ^ 0xffffffff) >>> 0;
}

function pngChunk(type: string, data: Buffer) {
  const body = Buffer.concat([Buffer.from(type, "ascii"), data]);
  const chunk = Buffer.alloc(body.length + 8);
  chunk.writeUInt32BE(data.length, 0);
  body.copy(chunk, 4);
  chunk.writeUInt32BE(crc32(body), 4 + body.length);
  return chunk;
}

export function png(width: number, height: number, paint: (x: number, y: number) => readonly number[]): Buffer {
  const stride = width * 3 + 1;
  const raw = Buffer.alloc(stride * height);
  for (let y = 0; y < height; y++) {
    for (let x = 0; x < width; x++) raw.set(paint(x, y), y * stride + 1 + x * 3);
  }
  const header = Buffer.alloc(13);
  header.writeUInt32BE(width, 0);
  header.writeUInt32BE(height, 4);
  header.set([8, 2, 0, 0, 0], 8);
  return Buffer.concat([
    Buffer.from([137, 80, 78, 71, 13, 10, 26, 10]),
    pngChunk("IHDR", header),
    pngChunk("IDAT", deflateSync(raw)),
    pngChunk("IEND", Buffer.alloc(0)),
  ]);
}
