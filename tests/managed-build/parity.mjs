import assert from "node:assert/strict";
import { randomUUID } from "node:crypto";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { readSourceTree } from "../../scripts/source-tree.ts";
import { freezeCandidate } from "../../src/deployments/source-digest-identity.ts";
import { folderArchiveEntries } from "../../src/lib/export-project-inventory.ts";
import { McpClient } from "../../src/mcp/client.ts";
import {
  cancelProjectBuild, readProjectBuild, readProjectBuildArtifacts,
  restoreProjectBuild, startProjectBuild,
} from "../../src/mcp/project-build.ts";
import { buildFixture } from "./cli.mjs";

const [binary, address, option] = process.argv.slice(2);
if (!binary || !address || option && option !== "--release-only") {
  throw Error("Run bun tests/managed-build/parity.mjs <packaged-konae> <local-installation-url> [--release-only].");
}
const url = new URL(address);
assert(["localhost", "127.0.0.1", "[::1]"].includes(url.hostname), "Use a disposable local installation.");
const root = await mkdtemp(path.join(tmpdir(), "konae-parity-"));

async function signUp() {
  const signup = await fetch(new URL("/_konae/owner/signup", url), {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({
      email: randomUUID() + "@example.test", password: randomUUID(),
      setupKey: process.env.KONAE_TEST_SETUP_KEY ?? "local-development-key",
    }),
  });
  assert.equal(signup.status, 200, await signup.text());
  const cookie = signup.headers.get("set-cookie")?.split(";")[0];
  assert(cookie, "Owner signup returned no session cookie.");
  return () => new McpClient(new URL("/mcp", url).href, {
    fetch: (input, init) => {
      const headers = new Headers(init.headers);
      headers.set("cookie", cookie);
      return fetch(input, { ...init, headers });
    },
  });
}

async function finish(client, run) {
  const signal = AbortSignal.timeout(360_000);
  while (!run.result) run = await readProjectBuild(client, run, { waitMs: 15000, signal });
  assert.equal(run.cursor, run.result.lastSeq);
  return run;
}

function appRequest(hostname, route, init) {
  const headers = new Headers(init?.headers);
  headers.set("host", url.port ? hostname + ":" + url.port : hostname);
  return fetch(new URL(route, url), { ...init, headers, redirect: "manual" });
}

async function reviewAndPublish(client, run, artifact, observedSourcesRevision) {
  const { projectId, candidateDigest } = run;
  const { buildRef, artifactDigest } = run.result;
  const review = { projectId, candidateDigest, buildRef, reviewedArtifactDigest: artifactDigest };
  const opened = await client.call("project_build_review", review);
  assert.equal(opened.reviewedArtifactDigest, artifactDigest);
  const reviewUrl = new URL(opened.url);
  assert(reviewUrl.hostname.endsWith(".review.localhost"));
  const preview = await appRequest(reviewUrl.hostname, reviewUrl.pathname + reviewUrl.search);
  assert.equal(preview.status, 200);
  assert.deepEqual(new Uint8Array(await preview.arrayBuffer()), artifact.files["dist/index.html"]);
  const previewHandler = await appRequest(reviewUrl.hostname, "/api/hello");
  assert.equal(previewHandler.status, 200, await previewHandler.clone().text());
  assert.deepEqual(await previewHandler.json(), { message: "Reviewed app", path: "/api/hello" });

  const plan = await client.call("release_plan", { ...review, observedSourcesRevision });
  assert.equal(plan.artifactDigest, artifactDigest);
  const receipt = await client.call("release_apply", { planId: plan.planId });
  assert.deepEqual((await client.call("release_read", { projectId, planId: plan.planId })).receipt, receipt);
  const deployed = (await client.call("project_inspect", { projectId })).deployment;
  assert.equal(deployed.hostname, receipt.hostname);
  const page = await appRequest(receipt.hostname, "/");
  assert.equal(page.status, 200);
  assert.deepEqual(new Uint8Array(await page.arrayBuffer()), artifact.files["dist/index.html"]);
  const hello = await appRequest(receipt.hostname, "/api/hello");
  assert.equal(hello.status, 200);
  assert.deepEqual(await hello.json(), { message: "Reviewed app", path: "/api/hello" });

  assert.equal((await appRequest(receipt.hostname, "/api/member")).status, 401);
  const signup = await appRequest(receipt.hostname, "/_konae/auth/signup", {
    method: "POST", headers: { "content-type": "application/json" },
    body: JSON.stringify({ email: randomUUID() + "@example.test", password: randomUUID() }),
  });
  assert.equal(signup.status, 200, await signup.text());
  const cookie = signup.headers.get("set-cookie")?.split(";")[0];
  assert(cookie, "App signup returned no session cookie.");
  const member = await appRequest(receipt.hostname, "/api/member", { headers: { cookie } });
  assert.equal(member.status, 200);
  assert.deepEqual(await member.json(), { alphabetLength: 64 });
  const exported = await client.call("project_export", { projectId });
  try {
    const entries = folderArchiveEntries(await client.download(exported.folder));
    const files = Object.fromEntries(entries.map(({ path, contents }) => [path, contents]));
    assert(!Object.hasOwn(files, "app/public/deleted.txt"));
    for (const [file, contents] of Object.entries(artifact.files)) {
      assert.deepEqual(Buffer.from(files[file]), Buffer.from(contents), file);
    }
  } finally {
    await Promise.all(Object.values(exported.downloads).map(transfer => client.cancel(transfer.transferId)));
  }
  return { reviewHost: reviewUrl.hostname, deploymentHost: receipt.hostname, artifactDigest, handler: "hello and member" };
}

try {
  const localFolder = path.join(root, "folder");
  const local = await buildFixture(path.resolve(binary), localFolder, path.join(root, "home"));
  const ownerSession = await signUp();
  const client = ownerSession();
  const session = await client.call("session_inspect");
  assert(session.ownerId && session.buildWorkerAvailable, "Expected an available build worker.");
  const { name, modules, manifest, signupPolicy, signInMethods } = JSON.parse(await readFile(path.join(localFolder, "konae.json")));
  const projectId = "build_" + randomUUID().replaceAll("-", "");
  const slug = "build-" + randomUUID().slice(0, 8);
  const snapshot = {
    id: projectId, name, slug, manifest, updatedAt: 1,
    ...await readSourceTree(path.join(localFolder, "app")), initialSettings: { modules, signupPolicy, signInMethods },
  };
  const earlier = { ...snapshot, files: { ...snapshot.files, "public/deleted.txt": "Old source" } };
  delete earlier.initialSettings;
  const transfer = await client.upload(new TextEncoder().encode(JSON.stringify(earlier)));
  try {
    const observed = await client.call("transfer_status", { transferId: transfer.transferId });
    assert.equal(observed.complete, true);
    assert.equal(observed.sha256, transfer.sha256);
    await client.call("project_create", { projectId, name, slug, manifest, sourcesTransferId: transfer.transferId });
  } finally {
    await client.cancel(transfer.transferId);
  }
  const inspected = await client.call("project_inspect", { projectId });
  const baseRevision = inspected.sourcesRevision;
  const saved = await client.call("project_sources_read", { projectId });
  assert.equal(saved.revision, baseRevision);
  const savedSources = JSON.parse(new TextDecoder().decode(await client.download(saved.transfer)));
  assert.equal(savedSources.files["public/deleted.txt"], "Old source");
  const scope = { ownerId: session.ownerId, baseRevision, modules: {} };
  const submit = async (project, requestId = randomUUID()) => {
    const { candidateDigest } = await freezeCandidate(project, scope);
    return startProjectBuild(client, { projectId, baseRevision, candidateDigest, requestId, snapshot: project });
  };
  const started = performance.now();
  const requestId = randomUUID();
  const admitted = await submit(snapshot, requestId);
  const retry = await submit(snapshot, requestId);
  assert.equal(admitted.buildId, retry.buildId);
  const reconnected = ownerSession();
  const run = await finish(reconnected, restoreProjectBuild(JSON.parse(JSON.stringify(admitted))));
  assert.equal(run.result.status, "succeeded", JSON.stringify(run.result));
  const remote = await readProjectBuildArtifacts(reconnected, run);
  assert.deepEqual(remote.inventory, local.entries);
  assert.equal(remote.artifactDigest, local.artifactDigest);
  assert(!Object.hasOwn(remote.files, "dist/deleted.txt"));
  for (const [file, contents] of Object.entries(remote.files)) {
    assert.deepEqual(Buffer.from(contents), await readFile(path.join(localFolder, file)), file);
  }
  const elapsed = Math.round(performance.now() - started);
  console.error(`Compared ${remote.inventory.length} files from local and managed builds (${remote.artifactDigest}).`);
  if (option !== "--release-only") {
    const brokenPath = "functions/member.ts";
    const broken = { ...snapshot, files: { ...snapshot.files, [brokenPath]: snapshot.files[brokenPath] + '\nconst bad: number = "broken";\n' } };
    const failed = await finish(client, await submit(broken));
    assert.equal(failed.result.status, "failed");
    assert.equal(failed.result.buildRef, undefined);
    assert(failed.diagnostics.some(d => d.path?.endsWith(brokenPath) && d.line > 0) ||
      failed.result.diagnostics.some(d => d.path?.endsWith(brokenPath) && d.line > 0), JSON.stringify(failed.result));
    const cancelled = await finish(client, await cancelProjectBuild(client, await submit(snapshot)));
    assert.equal(cancelled.result.status, "cancelled");
    assert.equal(cancelled.result.buildRef, undefined);
    const prior = await readProjectBuildArtifacts(client, run);
    assert.equal(prior.artifactDigest, remote.artifactDigest);
    console.error(`Read failed build ${failed.buildId}, cancelled build ${cancelled.buildId}, and the prior result.`);
  }
  const published = await reviewAndPublish(client, run, remote, baseRevision);
  console.log(JSON.stringify({ projectId, buildId: run.buildId, elapsedMs: elapsed, local, published }, null, 2));
} finally {
  await rm(root, { force: true, recursive: true });
}
