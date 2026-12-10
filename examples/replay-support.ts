import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { deflateSync } from "node:zlib";
import { McpClient } from "../src/mcp/client";
import type { SignupPolicy } from "../src/deployments/client";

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
  const build = Bun.spawn(["cargo", "build", "--offline", "--manifest-path", "kernel-rs/Cargo.toml"], {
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

export function spawnKernel(url: string, dataDir: string, setupKey: string, overrides?: NodeJS.ProcessEnv) {
  return Bun.spawn([kernelBinary], { cwd: repo, env: kernelEnvironment(url, dataDir, setupKey, overrides), stdout: "ignore", stderr: "inherit" });
}

export async function waitForKernel(kernel: ReturnType<typeof spawnKernel>, url: string, attempts: number, name?: string) {
  const port = new URL(url).port;
  const stopped = name ? `Kernel ${name} stopped before startup. Is port ${port} free?` : "The Kernel stopped before startup. Is the port taken?";
  for (let attempt = 0; attempt < attempts; attempt++) {
    assert.equal(kernel.exitCode, null, stopped);
    try { if ((await fetch(`${url}/_konae/health`)).ok) return; } catch {}
    await Bun.sleep(100);
  }
  assert.fail(name ? `Kernel ${name} did not start on port ${port}.` : "The Kernel did not start.");
}

export function clientWithHeaders(endpoint: string, headers: Record<string, string>, address?: () => string) {
  return new McpClient(endpoint, { fetch: (input, init) => {
    const merged = new Headers(init?.headers);
    for (const [name, value] of Object.entries(headers)) merged.set(name, value);
    if (address) merged.set("x-forwarded-for", address());
    return fetch(input, { ...init, headers: merged });
  } });
}

export async function ownerSession(url: string, email: string, password: string, setupKey: string) {
  const signup = await fetch(`${url}/_konae/owner/signup`, {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ email, password, setupKey }),
  });
  assert.equal(signup.status, 200, await signup.clone().text());
  return signup.headers.get("set-cookie")!.split(";")[0];
}

export async function setSignupPolicy(owner: McpClient, projectId: string, signupPolicy: Pick<SignupPolicy, "mode" | "allowlist">) {
  const { modules } = await owner.call<{ modules: { auth: { state: Record<string, unknown> } } }>("modules_read", { projectId });
  await owner.call("module_set", { projectId, module: "auth", options: { signupPolicy }, expected: modules.auth.state });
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
