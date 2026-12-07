import { afterAll, beforeAll, expect, test } from "bun:test";
import { Database } from "bun:sqlite";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { freezeCandidate, type CandidateProject } from "../src/deployments/source-digest-identity";
import { McpClient, type Transfer } from "../src/mcp/client";
import { appFetch, buildKernel, freshClient, kernelBinary, password, release, startKernel, type Kernel } from "./kernel-harness";

let kernel: Kernel;
let directory: string;
let bob: McpClient;
let ownerId: string;
const project: CandidateProject = {
  id: "build_jobs_test", name: "Build jobs", slug: "build-jobs", updatedAt: 1,
  manifest: { version: 1, visibility: "public" }, directories: [],
  files: { "index.html": "<main>Saved</main>", "image.bin": "AP8=" }, encodings: { "image.bin": "base64" },
};
const projectId = project.id;

function heartbeat() {
  const db = new Database(path.join(kernel.data, "builds", "jobs.sqlite"));
  try {
    const profile = { mode: "production", tools: { cli: "a".repeat(64) }, recipeVersion: "1",
      installPolicy: "public-npm-offline", architecture: "arm64", libc: "glibc", imageDigest: "b".repeat(64) };
    db.query("INSERT OR REPLACE INTO build_worker_profile VALUES(1,?,?)").run(JSON.stringify(profile), Date.now());
  } finally { db.close(); }
}

async function token(scope: string, ids = [projectId]) {
  const { token } = await kernel.owner.call<{ token: string }>("token_create", { scopes: [scope], projectIds: ids });
  await kernel.owner.call("tokens_list");
  return new McpClient(kernel.url + "/mcp", { token });
}

beforeAll(async () => {
  await buildKernel();
  directory = await mkdtemp(path.join(tmpdir(), "konae-builds-test-"));
  kernel = await startKernel({ data: directory, port: 23800 + Math.floor(Math.random() * 500),
    ownerEmail: "build-owner@owner.test", setupKey: "build-jobs-local-test",
    env: { KONAE_MANAGED_BUILDS: "1" } });
  await kernel.stop();
  const invitation = Bun.spawnSync([kernelBinary, "owner-code-create"], { env: kernel.env });
  const code = invitation.stdout.toString().match(/shown once: (\S+)/)?.[1];
  expect(code).toBeTruthy();
  await kernel.start();
  const response = await fetch(kernel.url + "/_konae/owner/signup", { method: "POST",
    headers: { "content-type": "application/json", "x-forwarded-for": freshClient() },
    body: JSON.stringify({ email: "build-peer@owner.test", password, code }) });
  expect(response.status).toBe(200);
  const cookie = response.headers.get("set-cookie")?.split(";")[0];
  if (!cookie) throw Error("Missing peer session.");
  bob = new McpClient(kernel.url + "/mcp", { fetch: (url, init) => {
    const headers = new Headers(init?.headers); headers.set("cookie", cookie); return fetch(url, { ...init, headers });
  } });
  ownerId = (await kernel.owner.call<{ ownerId: string }>("session_inspect")).ownerId;
  const upload = await kernel.owner.upload(new TextEncoder().encode(JSON.stringify(project)));
  await kernel.owner.call("project_create", { projectId, name: project.name, sourcesTransferId: upload.transferId });
  expect(await kernel.owner.call("project_inspect", { projectId })).toMatchObject({ sourcesRevision: 1 });
  await kernel.owner.cancel(upload.transferId);
}, 180_000);

afterAll(async () => { await kernel?.stop(); if (directory) await rm(directory, { recursive: true, force: true }); });

test("enabling managed builds preserves an app already using the default review hostname", async () => {
  const data = await mkdtemp(path.join(tmpdir(), "konae-review-host-"));
  let installation: Kernel | undefined;
  try {
    installation = await startKernel({ data, port: 27000 + Math.floor(Math.random() * 500),
      ownerEmail: "review-owner@example.invalid", setupKey: "review-host-fixture",
      env: { KONAE_MANAGED_BUILDS: "0" } });
    const project = { id: "review_host_fixture", slug: "review", name: "Review", manifest: { visibility: "public" } };
    const files = { "index.html": "<main>Existing app</main>" };
    await installation.owner.call("project_create", { projectId: project.id, slug: project.slug, name: project.name });
    const published = await release(installation.owner, {
      project: { ...project, files }, visibility: "public",
      artifact: { version: 1, entrypoint: "index.html", files },
    }, project.id);
    expect(published.receipt.hostname).toBe("review.localhost");
    const readPage = async (server: Kernel) => {
      const observed = await server.owner.call("project_inspect", { projectId: project.id });
      expect(observed).toMatchObject({ deployment: { hostname: "review.localhost" } });
      const response = await appFetch(server, "review.localhost", "/");
      expect(response.status).toBe(200);
      expect(await response.text()).toContain(files["index.html"]);
    };
    await readPage(installation);
    await installation.stop();
    installation.env.KONAE_MANAGED_BUILDS = "1";
    await installation.start();
    expect(await installation.owner.call("session_inspect")).toMatchObject({ managedBuilds: true });
    await readPage(installation);
  } finally {
    await installation?.stop();
    await rm(data, { recursive: true, force: true });
  }
}, 30_000);

test("MCP binds a candidate, recovers queued work after restart and reads cancellation to its final cursor", async () => {
  const writer = await token("write");
  const reader = await token("read");
  const publisher = await token("publish");
  const { candidateDigest } = await freezeCandidate(project, { ownerId, baseRevision: 1, modules: {} });
  const args = { projectId, baseRevision: 1, candidateDigest, mode: "production", requestId: "queued-build" };
  expect(await writer.call("session_inspect")).toMatchObject({ buildWorkerAvailable: false,
    can: { projectBuild: true, projectBuildCancel: true, projectBuildRead: true, projectDependenciesEdit: true } });
  expect(await reader.call("session_inspect")).toMatchObject({ can: { projectBuild: false, projectBuildCancel: false, projectBuildRead: true } });
  expect(await publisher.call("session_inspect")).toMatchObject({ can: { projectBuild: true, projectDependenciesEdit: false } });
  await expect(writer.call("project_build", args)).rejects.toThrow("unavailable");
  heartbeat();
  await expect(writer.call("project_build", { ...args, candidateDigest: "0".repeat(64) })).rejects.toThrow("digest");
  await expect(writer.call("project_build", { ...args, baseRevision: 0 })).rejects.toThrow("Current revision is 1");
  await expect(reader.call("project_build", args)).rejects.toThrow("permission");
  const created = await Promise.all([writer, publisher].map(client => client.call<{ buildId: string }>("project_build", args)));
  const buildId = created[0].buildId;
  expect(created[1].buildId).toBe(buildId);
  const key = { projectId, buildId };
  const page = await reader.call<{ nextCursor: number }>("project_build_read", { projectId, requestId: args.requestId });
  expect(page).toMatchObject({ buildId, candidateDigest, state: "queued" });
  await expect(bob.call("project_build_read", key)).rejects.toThrow("access denied");
  await expect(bob.call("project_build_cancel", key)).rejects.toThrow("access denied");
  const other = "other_build_project";
  await kernel.owner.call("project_create", { projectId: other, name: "Other project" });
  expect(await kernel.owner.call("project_inspect", { projectId: other })).toMatchObject({ sourcesRevision: 0 });
  const unrelated = await token("write", [other]);
  await expect(unrelated.call("project_build_read", key)).rejects.toThrow("outside this token");
  await expect(unrelated.call("project_build_cancel", key)).rejects.toThrow("outside this token");
  await expect(kernel.owner.call("project_build_read", { projectId: other, buildId })).rejects.toThrow("not found");
  await expect(writer.call("project_build", { ...args, candidateDigest: "1".repeat(64) })).rejects.toThrow();
  const observed = await publisher.call<{ sourcesTransfer: Transfer }>("project_build_read", { ...key, sources: true });
  const snapshot = JSON.parse(new TextDecoder().decode(await publisher.download(observed.sourcesTransfer)));
  expect(snapshot.files).toEqual(project.files);
  await publisher.cancel(observed.sourcesTransfer.transferId);
  await kernel.stop();
  await kernel.start();
  const subscribed = reader.call<{ result: { lastSeq: number }; nextCursor: number }>("project_build_read", { ...key, after: page.nextCursor, waitMs: 2000 });
  await writer.call("project_build_cancel", key);
  const terminal = await subscribed;
  expect(terminal).toMatchObject({ buildId, result: { status: "cancelled" } });
  expect(terminal.nextCursor).toBe(terminal.result.lastSeq);
  expect(await publisher.call("project_build_cancel", key)).toMatchObject({ state: "cancelled" });
  const empty = await reader.call("project_build_read", { ...key, after: terminal.nextCursor });
  expect(empty).toMatchObject({ events: [], nextCursor: terminal.nextCursor, result: { lastSeq: terminal.nextCursor } });
  expect(await writer.call("project_build", args)).toMatchObject({ buildId, state: "cancelled" });
}, 20_000);

test("MCP keeps a transferred proposal separate from saved sources and validates exact npm edits", async () => {
  heartbeat();
  const edited = { ...project, files: { "index.html": "<main>Proposal</main>" }, encodings: {} };
  const { candidateDigest } = await freezeCandidate(edited, { ownerId, modules: {}, baseRevision: 1 });
  const args = { projectId, baseRevision: 1, mode: "production", candidateDigest, requestId: "transfer-build" };
  const encode = (value: object) => new TextEncoder().encode(JSON.stringify(value));
  const first = await kernel.owner.upload(encode(edited), projectId);
  const second = await kernel.owner.upload(encode(edited), projectId);
  const wrong = await kernel.owner.upload(encode(project), projectId);
  const writer = await token("write");
  const { buildId } = await writer.call<{ buildId: string }>("project_build", { ...args, sourcesTransferId: first.transferId });
  const key = { projectId, buildId };
  const frozen = await writer.call<{ sourcesTransfer: Transfer }>("project_build_read", { ...key, sources: true });
  expect(JSON.parse(new TextDecoder().decode(await writer.download(frozen.sourcesTransfer))).files).toEqual(edited.files);
  await writer.cancel(frozen.sourcesTransfer.transferId);
  expect(await writer.call("project_build", { ...args, sourcesTransferId: second.transferId })).toMatchObject({ buildId });
  await expect(writer.call("project_build", { ...args, sourcesTransferId: wrong.transferId })).rejects.toThrow();
  await writer.call("project_build_cancel", key);
  expect(await writer.call("project_build_read", key)).toMatchObject({ state: "cancelled" });
  for (const upload of [first, second, wrong]) await kernel.owner.cancel(upload.transferId);
  const edit = { projectId, baseRevision: 1, root: "app", package: "@test/example", version: "1.2.3", requestId: "dep-test" };
  for (const bad of [{ version: "^1.0.0" }, { version: "latest" }, { package: "file:local" }, { package: "two words" }]) {
    await expect(writer.call("project_dependencies_edit", { ...edit, ...bad })).rejects.toThrow();
  }
  await expect((await token("publish")).call("project_dependencies_edit", edit)).rejects.toThrow("permission");
  const queued = await writer.call<{buildId:string}>("project_dependencies_edit", edit);
  expect(await writer.call("project_build_read", { projectId, requestId: edit.requestId })).toMatchObject({
    buildId: queued.buildId, state: "queued" });
  await writer.call("project_build_cancel", { projectId, buildId: queued.buildId });
  expect(await writer.call("project_build_read", { projectId, buildId: queued.buildId })).toMatchObject({ state: "cancelled" });
}, 20_000);

test("a conversation stages its candidate and reconciles only the admitted build", async () => {
  heartbeat();
  const conversationId = "build-review";
  const executorId = "editor-fixture";
  const base = `${kernel.url}/_konae/projects/${projectId}/conversations`;
  const headers = { origin: kernel.url, cookie: kernel.ownerCookie, "content-type": "application/json", "x-konae-owner-id": ownerId };
  const create = await fetch(base, { method: "POST", headers, body: JSON.stringify({
    id: conversationId, formatVersion: 1, piVersion: "1.5.2", registryVersion: "1", title: "Build fixture",
  }) });
  expect(create.status).toBe(200);
  const claim = await fetch(`${base}/${conversationId}/claim`, { method: "POST", headers,
    body: JSON.stringify({ expectedGeneration: 0, executorId, continueExplicitly: true }) });
  expect(claim.status).toBe(200);
  const { generation } = await claim.json();
  const identity = { conversationId, executorId, generation, projectId };
  const call = <T>(name: string, args: object, callId: string, observesCallId?: string) =>
    kernel.owner.callForAgent<T>(name, args, { ...identity, callId, observesCallId });
  const bytes = new TextEncoder().encode(JSON.stringify(project));
  const sha256 = new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
  const upload = await call<Transfer>("transfer_begin", { projectId, size: bytes.length, sha256 }, "begin");
  await call("transfer_write", { transferId: upload.transferId, offset: 0, data: Buffer.from(bytes).toString("base64") }, "write");
  await call("transfer_complete", { transferId: upload.transferId }, "complete");
  expect(await call("transfer_status", { transferId: upload.transferId }, "status")).toMatchObject({ complete: true, sha256 });
  const { candidateDigest } = await freezeCandidate(project, { ownerId, baseRevision: 1, modules: {} });
  const requestId = "agent-build";
  const outside = await kernel.owner.upload(bytes, projectId);
  const args = { projectId, baseRevision: 1, mode: "production", candidateDigest, requestId };
  await expect(call("project_build", { ...args, sourcesTransferId: outside.transferId }, "outside"))
    .rejects.toThrow("this conversation and project");
  await kernel.owner.cancel(outside.transferId);
  await expect(call("project_build", { ...args, candidateDigest: "0".repeat(64) }, "refused"))
    .rejects.toThrow("digest");
  await expect(call("project_build_read", { projectId, requestId }, "check-refusal")).rejects.toThrow("not found");
  const { buildId } = await call<{ buildId: string }>("project_build", {
    ...args, sourcesTransferId: upload.transferId,
  }, "admit");
  await expect(call("project_build_read", { projectId, requestId: "another-job" }, "wrong-observation", "admit")).rejects.toThrow("read-back");
  expect(await call("project_build_read", { projectId, requestId }, "observation", "admit")).toMatchObject({ buildId, state: "queued" });
  await call("project_build_cancel", { projectId, buildId }, "cancel");
  expect(await call("project_build_read", { projectId, buildId }, "cancel-observation", "cancel")).toMatchObject({ result: { status: "cancelled" } });
  await call("transfer_cancel", { transferId: upload.transferId }, "cleanup");
  await expect(call("transfer_status", { transferId: upload.transferId }, "confirm-cleanup")).rejects.toThrow("not found");
}, 20_000);

test("a full project queue refuses new requests and admits them after a cancellation", async () => {
  heartbeat();
  const { candidateDigest } = await freezeCandidate(project, { ownerId, baseRevision: 1, modules: {} });
  const args = { projectId, candidateDigest, baseRevision: 1, mode: "production" };
  const queue = (requestId: string) => kernel.owner.call<{ buildId: string }>("project_build", { ...args, requestId });
  const read = (requestId: string) => kernel.owner.call("project_build_read", { projectId, requestId });
  const cancel = async (job: { buildId: string }) => {
    const key = { projectId, buildId: job.buildId };
    await kernel.owner.call("project_build_cancel", key);
    expect(await kernel.owner.call("project_build_read", key)).toMatchObject({ state: "cancelled" });
  };
  const first = await queue("capacity-a");
  expect(await read("capacity-a")).toMatchObject({ buildId: first.buildId, state: "queued" });
  const second = await queue("capacity-b");
  expect(await read("capacity-b")).toMatchObject({ buildId: second.buildId, state: "queued" });
  await expect(queue("capacity-c")).rejects.toThrow("queue is full for this project");
  await expect(read("capacity-c")).rejects.toThrow("not found");
  await cancel(first);
  const third = await queue("capacity-c");
  expect(await read("capacity-c")).toMatchObject({ buildId: third.buildId, state: "queued" });
  await cancel(second);
  await cancel(third);
}, 20_000);
