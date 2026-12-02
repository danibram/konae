import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { createHash, randomUUID } from "node:crypto";
import { cp, mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { FUNCTIONS_ABI, parseFunctions, serverFolderEntries } from "../../../src/kernel/functions.ts";

const [out] = process.argv.slice(2);
const image = "ghcr.io/danibram/konae-kernel@sha256:39407ed8f53239d9acfa4c87f719c7d7cc21a5563b71eb0439a4a95dc700566b";
const docker = (...args) => execFileSync("docker", args, { encoding: "utf8" }).trim();
const sha = bytes => createHash("sha256").update(bytes).digest("hex");
const { files: hashes } = JSON.parse(await readFile(path.join(out, "results.json")));
const { files } = JSON.parse(await readFile(path.join(out, "chrome.json")));
const temp = await mkdtemp(path.join(tmpdir(), "konae-guest-runtime-"));
const app = path.join(temp, "probe");
let container;
try {
  await cp(path.join(import.meta.dir, "fixture"), path.join(app, "app"), { recursive: true });
  for (const [file, b64] of Object.entries(files)) {
    assert.match(file, /^(dist\/[\w./-]+|server\/ping\.mjs)$/);
    assert.ok(!file.split("/").includes(".."));
    const bytes = Buffer.from(b64, "base64");
    assert.equal(sha(bytes), hashes[file]);
    await mkdir(path.dirname(path.join(app, file)), { recursive: true });
    await writeFile(path.join(app, file), bytes);
  }
  const declaration = JSON.stringify({ version: 1, functions: { ping: {
    entry: "functions/ping.ts", mount: "/api/ping", methods: ["GET"], access: "anonymous"
  } } });
  await writeFile(path.join(app, "app/functions.json"), declaration);
  const manifest = parseFunctions(declaration);
  const bundle = await readFile(path.join(app, "server/ping.mjs"), "utf8");
  const entries = await serverFolderEntries({ version: 1, abi: FUNCTIONS_ABI, manifest, bundles: { ping: bundle } });
  const metadata = entries.find(entry => entry.path === "server/manifest.json");
  await writeFile(path.join(app, metadata.path), metadata.contents);
  await writeFile(path.join(app, "konae.json"), JSON.stringify({
    id: "probe", slug: "probe", name: "Unkernel probe", kernel: "0.13.0",
    visibility: "public", manifest: {}, signupPolicy: { mode: "open" },
    signInMethods: ["password"], modules: { functions: { on: true }, auth: { on: true } }
  }));
  container = docker("run", "-d", "--platform", "linux/arm64", "-p", "127.0.0.1::8787",
    "-e", "KONAE_HOST_SUFFIX=localhost", "-e", "KONAE_PUBLIC_ORIGIN=http://localhost:8787",
    "-e", "KONAE_FUNCTIONS_RUNNER_KIND=wasm", "-e", "KONAE_MAIL_TRANSPORT=development",
    "-v", temp + ":/seed:ro", "--entrypoint", "sh", image, "-ec",
    "mkdir -p /kernel/apps && cp -R /seed/probe /kernel/apps/ && chown -R 10001:10001 /kernel/apps && exec /usr/local/bin/kernel");
  const origin = "http://" + docker("port", container, "8787/tcp");
  const headers = { Host: "probe.localhost", Origin: "http://probe.localhost" };
  const get = (pathname, options = {}) => fetch(origin + pathname, {
    ...options, signal: AbortSignal.timeout(10000), headers: { ...headers, ...options.headers }
  });
  const deadline = Date.now() + 180_000;
  while (true) {
    const ready = await get("/_konae/health").then(res => res.ok, () => false);
    if (ready) break;
    if (Date.now() >= deadline || docker("inspect", "-f", "{{.State.Running}}", container) !== "true") {
      throw Error("Kernel startup failed: " + docker("logs", "--tail", "12", container));
    }
    await Bun.sleep(500);
  }
  const ping = await get("/api/ping");
  assert.equal(ping.status, 200);
  const reply = await ping.json();
  assert.deepEqual(reply, { message: "pong", path: "/api/ping" });
  assert.match(docker("top", container), /functions-runner-wasm --function-worker/);
  const servedBundle = docker("exec", container, "sha256sum", "/kernel/apps/probe/server/ping.mjs").split(" ")[0];
  assert.equal(servedBundle, hashes["server/ping.mjs"]);
  async function session(cookie) {
    const res = await get("/_konae/mcp", {
      method: "POST",
      headers: { Cookie: cookie, "Content-Type": "application/json", Accept: "application/json, text/event-stream", "MCP-Protocol-Version": "2025-11-25" },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "auth_session", arguments: {} } })
    });
    const data = await res.json();
    if (res.status === 401 || data.result?.content?.[0]?.text === "authentication-required") return "anonymous";
    assert.equal(res.status, 200);
    return data.result.structuredContent.result.role;
  }
  const anonymous = await get("/");
  assert.equal(anonymous.status, 200);
  const guestHtml = Buffer.from(await anonymous.arrayBuffer());
  assert.equal(await session(""), "anonymous");
  const signup = await get("/_konae/auth/signup", {
    method: "POST", headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ email: randomUUID() + "@example.test", password: randomUUID() })
  });
  assert.equal(signup.status, 200);
  const cookie = signup.headers.get("set-cookie").split(";")[0];
  assert.equal(await session(cookie), "member");
  const signedIn = await get("/", { headers: { Cookie: cookie } });
  assert.equal(signedIn.status, 200);
  const memberHtml = Buffer.from(await signedIn.arrayBuffer());
  await writeFile(path.join(out, "kernel-result.json"), JSON.stringify({
    image, runner: "functions-runner-wasm", bundleSHA256: servedBundle, status: ping.status, reply,
    page: { built: hashes["dist/index.html"], anonymous: sha(guestHtml), member: sha(memberHtml) }
  }, null, 2) + "\n");
} finally {
  try {
    if (container) docker("rm", "-f", container);
  } finally {
    await rm(temp, { recursive: true, force: true });
  }
}
