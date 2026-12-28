import assert from "node:assert/strict";
import { cp, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import initSqlJs from "sql.js";
import { McpClient } from "../../src/mcp/client";
import type { AppSettings, SignupPolicy } from "../../src/lib/app-folder";
import { appDir, buildLocal, setSecret } from "../../scripts/konae";
import { buildKernel, clientWithHeaders, ownerSession, publishFixture, spawnKernel, waitForKernel } from "../replay-support";
import { createCapsuleValidator } from "../../src/agent/gate";

export type Receipt = { id: string; hostname: string; url: string };
export type Published = { receipt: Receipt; host: string; projectId: string };

export type Kit = {
  url: string;
  dataDir: string;
  owner: McpClient;
  pass(flow: string, result: string): void;
  publish(dir: string, options: { projectId: string; visibility: "public" | "private"; signup?: SignupPolicy; initialModules?: AppSettings["modules"]; files?: Record<string, string>; secrets?: Record<string, string>; manifest?: Record<string, unknown> }): Promise<Published>;
  planRefusal(dir: string, projectId: string, files: Record<string, string>): Promise<string>;
  gateRefusal(files: { "schema.sql": string; "actions.json": string }): Promise<{ message: string; detail?: string }>;
  appFetch(host: string, options?: { cookie?: string; address?: string }): typeof fetch;
  runtime(host: string, cookie?: string): McpClient;
  signup(host: string, email: string): Promise<string>;
  address(): string;
  errorText(promise: Promise<unknown>): Promise<string>;
};

export async function probe(name: string, defaultPort: number, body: (kit: Kit) => Promise<void>, options: { env?: Record<string, string> } = {}) {
  const port = Number(process.env.KONAE_PROBE_PORT ?? defaultPort);
  assert(Number.isInteger(port) && port >= 1024 && port <= 65535, "Set KONAE_PROBE_PORT to a free local port.");
  const url = `http://127.0.0.1:${port}`;
  const scratch = await mkdtemp(path.join(tmpdir(), `konae-probe-${name}-`));
  const dataDir = path.join(scratch, "data");
  const setupKey = crypto.randomUUID();
  let kernel: ReturnType<typeof spawnKernel> | undefined;
  let counter = 0;
  const address = () => { counter += 1; return `198.18.${Math.floor(counter / 250)}.${(counter % 250) + 1}`; };
  const errorText = async (promise: Promise<unknown>) => {
    try { await promise; } catch (error) { return error instanceof Error ? error.message : String(error); }
    throw Error("Expected a refusal, but the call succeeded.");
  };
  try {
    if (!process.env.KONAE_BIN) await buildKernel();
    kernel = spawnKernel(url, dataDir, setupKey, {
      ...(process.env.KONAE_SCHEDULE_MIN_SECONDS ? { KONAE_SCHEDULE_MIN_SECONDS: process.env.KONAE_SCHEDULE_MIN_SECONDS } : {}),
      ...options.env,
    }, process.env.KONAE_BIN);
    await waitForKernel(kernel, url, 100, name);
    const cookie = await ownerSession(url, "owner@probe.example", crypto.randomUUID(), setupKey);
    const owner = clientWithHeaders(`${url}/mcp`, { cookie });

    const capsule = async (dir: string, files: Record<string, string> = {}) => {
      const copy = await mkdtemp(path.join(scratch, "capsule-"));
      const app = appDir(copy);
      await cp(dir, app, { recursive: true, filter: (source) => !source.endsWith("replay.ts") && !source.endsWith("README.md") });
      for (const [file, text] of Object.entries(files)) await writeFile(path.join(app, file), text);
      const { artifact } = await buildLocal(copy);
      const sources: Record<string, string> = {};
      for (const file of ["index.html", "schema.sql", "actions.json"]) sources[file] = await readFile(path.join(app, file), "utf8");
      return { artifact, sources };
    };
    const created = new Set<string>();
    const release = async (dir: string, projectId: string, visibility: "public" | "private", files: Record<string, string>, extra: object = {}, secrets: Record<string, string> = {}, manifest: Record<string, unknown> = {}) => {
      const project = { id: projectId, name: projectId, slug: projectId.replaceAll("_", "-"), manifest: { version: 1, visibility, ...manifest } };
      if (!created.has(projectId)) {
        await owner.call("project_create", { projectId, name: project.name, slug: project.slug, manifest: project.manifest });
        created.add(projectId);
      }
      for (const [name, value] of Object.entries(secrets)) await setSecret(owner, projectId, name, value);
      const { artifact, sources } = await capsule(dir, files);
      const bytes = new TextEncoder().encode(JSON.stringify({ project: { ...project, files: sources }, visibility, artifact, ...extra }));
      const upload = await owner.upload(bytes, projectId);
      try {
        return await publishFixture(owner, projectId, upload.transferId);
      } finally { await owner.cancel(upload.transferId).catch(() => {}); }
    };
    const gate = createCapsuleValidator(() => initSqlJs());

    const appFetch = (host: string, options: { cookie?: string; address?: string } = {}): typeof fetch => (input, init) => {
      const headers = new Headers(init?.headers);
      headers.set("host", host);
      headers.set("x-forwarded-for", options.address ?? address());
      if (options.cookie) headers.set("cookie", options.cookie);
      return fetch(input, { ...init, headers });
    };
    const kit: Kit = {
      url, dataDir, owner, address, errorText, appFetch,
      pass: (flow, result) => console.log(`PASS ${flow}. ${result}`),
      async publish(dir, options) {
        const receipt = await release(dir, options.projectId, options.visibility, options.files ?? {}, {
          ...(options.signup ? { initialSignupPolicy: { ...options.signup, allowlist: options.signup.allowlist ?? [] } } : {}),
          ...(options.initialModules ? { initialModules: options.initialModules } : {}),
        }, options.secrets, options.manifest);
        return { receipt, host: receipt.hostname, projectId: options.projectId };
      },
      planRefusal: (dir, projectId, files) => errorText(release(dir, projectId, "public", files)),
      async gateRefusal(files) {
        const result = await gate.validate(files);
        assert.equal(result.ok, false, "The Validation Gate passed sources it should refuse.");
        return { message: result.errors[0].message, detail: result.errors[0].detail };
      },
      runtime: (host, cookie) => new McpClient(`${url}/_konae/mcp`, { fetch: appFetch(host, { cookie }) }),
      async signup(host, email) {
        const answer = await appFetch(host)(`${url}/_konae/auth/signup`, {
          method: "POST", headers: { "content-type": "application/json" }, body: JSON.stringify({ email, password: crypto.randomUUID() }),
        });
        assert.equal(answer.status, 200, await answer.clone().text());
        return answer.headers.get("set-cookie")!.split(";")[0];
      },
    };
    await body(kit);
    console.log(`Probe ${name} passed.`);
  } catch (error) {
    console.error(error);
    process.exitCode = 1;
  } finally {
    kernel?.kill();
    await kernel?.exited;
    await rm(scratch, { recursive: true, force: true });
  }
}
