import { existsSync } from "node:fs";
import { mkdir, open, readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { McpClient, encodeBase64, type Transfer } from "../src/mcp/client";
import { buildKernel as compileKernel, clientWithHeaders, kernelBinary, kernelEnvironment, ownerSession, publishTransfer, waitForKernel } from "../examples/replay-support";
import type { PackageManifest } from "../src/lib/portable-package";

export { kernelBinary, setSignupPolicy, type Deployment } from "../examples/replay-support";

let kernelBuild = process.env.KONAE_TEST_BUILT_KERNEL === kernelBinary ? Promise.resolve() : undefined;
export function buildKernel() {
  return kernelBuild ??= compileKernel();
}

export const password = "kernel-harness-password";
let nextClient = 0;
export const freshClient = () => { nextClient++; return `198.18.${Math.floor(nextClient / 250) % 250}.${nextClient % 250 + 1}`; };

const functionsRunner = process.env.KONAE_FUNCTIONS_RUNNER ?? "/usr/local/lib/konae/functions-runner-wasm";
const functionsPreparer = process.env.KONAE_FUNCTIONS_PREPARER ?? "/usr/local/lib/konae/functions-prepare";
export const functionsReady = existsSync(functionsRunner) && existsSync(functionsPreparer);
if (!functionsReady && (process.env.KONAE_FUNCTIONS_RUNNER || process.env.KONAE_FUNCTIONS_PREPARER)) {
  throw Error("Set KONAE_FUNCTIONS_RUNNER and KONAE_FUNCTIONS_PREPARER to the built Wasm binaries.");
}

export async function functionsEnv(data: string): Promise<Record<string, string>> {
  if (!functionsReady) return {};
  const cache = path.join(data, "wasm-cache");
  await mkdir(cache, { recursive: true, mode: 0o700 });
  return {
    KONAE_FUNCTIONS_RUNNER: functionsRunner, KONAE_FUNCTIONS_PREPARER: functionsPreparer, KONAE_FUNCTIONS_WASM_CACHE: cache,
    KONAE_FUNCTIONS_DEVELOPMENT: "1", KONAE_FUNCTIONS_TIMEOUT_MS: "10000",
  };
}

export type Kernel = {
  url: string;
  data: string;
  env: Record<string, string>;
  owner: McpClient;
  ownerCookie: string;
  stop(): Promise<void>;
  start(): Promise<void>;
  mailbox(): Promise<{ to: string; purpose: string; link: string; scope: string }[]>;
};

export async function startKernel(options: { port: number; data: string; setupKey: string; ownerEmail: string; env?: Record<string, string>; signIn?: boolean }): Promise<Kernel> {
  const url = `http://127.0.0.1:${options.port}`;
  const env = kernelEnvironment(url, options.data, options.setupKey, options.env ?? {}) as Record<string, string>;
  let child: ReturnType<typeof Bun.spawn> | undefined;
  const start = async () => {
    const instance = Bun.spawn([kernelBinary], { env, stdout: "pipe", stderr: "inherit" });
    child = instance;
    await waitForKernel(instance, url, 150);
  };
  const stop = async () => { if (child && child.exitCode === null) { child.kill(); await child.exited; } };
  await start();
  const ownerCookie = await ownerSession(
    url, options.ownerEmail, password, options.signIn ? undefined : options.setupKey, freshClient(),
  ).catch(async error => {
    await stop();
    throw error;
  });
  const owner = clientWithHeaders(`${url}/mcp`, { cookie: ownerCookie });
  const mailbox = async () => (await Bun.file(path.join(options.data, "mailbox.jsonl")).text().catch(() => ""))
    .trim().split("\n").filter(Boolean).map((line) => JSON.parse(line));
  return { url, data: options.data, env, owner, ownerCookie, stop, start, mailbox };
}

export function runtime(kernel: Kernel, hostname: string, cookie?: string) {
  return new McpClient(`${kernel.url}/_konae/mcp`, { fetch: (input, init) => {
    const headers = new Headers(init?.headers); headers.set("host", hostname);
    if (cookie) headers.set("cookie", cookie);
    return fetch(input, { ...init, headers });
  } });
}

export function appFetch(kernel: Kernel, hostname: string, route: string, init: RequestInit = {}) {
  const headers = new Headers(init.headers);
  headers.set("host", hostname);
  headers.set("x-forwarded-for", freshClient());
  if (init.body && !headers.has("content-type")) headers.set("content-type", "application/json");
  return fetch(`${kernel.url}${route}`, { ...init, headers, redirect: "manual" });
}

export async function account(kernel: Kernel, hostname: string, route: "signup" | "login", email: string) {
  const response = await appFetch(kernel, hostname, `/_konae/auth/${route}`, { method: "POST", body: JSON.stringify({ email, password }) });
  if (response.status !== 200) throw Error(`${route} for ${email} answered ${response.status}: ${await response.text()}`);
  return response.headers.get("set-cookie")!.split(";")[0];
}

export async function release(client: McpClient, payload: object, projectId: string) {
  const upload = await client.upload(new TextEncoder().encode(JSON.stringify(payload)), projectId);
  try {
    return await publishTransfer(client, projectId, upload.transferId);
  } finally { await client.cancel(upload.transferId).catch(() => {}); }
}

export type Captured = { manifest: PackageManifest; files: Record<string, string> };

async function uploadFile(client: McpClient, file: string, content: { name: string; size: number; sha256: string }, projectId: string) {
  const transfer = await client.call<Transfer>("transfer_begin", { projectId, size: content.size, sha256: content.sha256, component: content.name });
  const handle = await open(file, "r");
  try {
    const buffer = new Uint8Array(transfer.chunkBytes);
    for (let offset = 0; offset < content.size;) {
      const { bytesRead } = await handle.read(buffer, 0, Math.min(buffer.length, content.size - offset), offset);
      await client.call("transfer_write", { transferId: transfer.transferId, offset, data: encodeBase64(buffer.subarray(0, bytesRead)) });
      offset += bytesRead;
    }
  } finally { await handle.close(); }
  await client.call("transfer_complete", { transferId: transfer.transferId });
  return transfer.transferId;
}

export async function importPackage(client: McpClient, captured: Captured, projectId: string, name = "Imported app") {
  await client.call("project_create", { projectId, name }).catch((error: Error) => {
    if (!/exists|already/i.test(error.message)) throw error;
  });
  const components: Record<string, string> = {};
  for (const content of captured.manifest.contents) components[content.name] = await uploadFile(client, captured.files[content.name], content, projectId);
  const payload = JSON.parse(await readFile(captured.files.release, "utf8"));
  payload.project.id = projectId;
  payload.initialPackage = { manifest: captured.manifest, components };
  try {
    return await release(client, payload, projectId);
  } finally {
    for (const id of Object.values(components)) await client.cancel(id).catch(() => {});
  }
}

export async function scratchFile(directory: string, name: string, bytes: string | Uint8Array) {
  const file = path.join(directory, name);
  await writeFile(file, bytes);
  return file;
}
