import { expect, test as base, type BrowserContext, type Page, type Response } from "playwright/test";
import { McpClient, type Transfer } from "../../src/mcp/client";
import { freezeCandidate } from "../../src/deployments/source-digest-identity";
import type { MiniAppProject } from "../../src/lib/types";
import { readProjectBuildArtifacts, resumeProjectBuild, readProjectBuild, type ProjectBuildResult } from "../../src/mcp/project-build";

type Session = {
  ownerId: string;
  managedBuilds: boolean;
  buildWorkerAvailable: boolean;
  can: Record<string, boolean>;
};
type Owner = { client: McpClient; id: string };
type Job = { projectId: string; buildId: string; inputDigest: string; candidateDigest: string };
type Event = Pick<Job, "buildId" | "candidateDigest"> & { seq: number; kind: string; stream?: string; text?: string };
type LogPage = Job & {
  state: string;
  events: Event[];
  nextCursor: number;
  truncated: boolean;
  result?: ProjectBuildResult;
};

async function signUpOwner(context: BrowserContext, baseURL: string | undefined) {
  const signup = await context.request.post(new URL("/_konae/owner/signup", baseURL).href, {
    data: {
      email: `build-${crypto.randomUUID()}@example.test`,
      password: `Owner-${crypto.randomUUID()}`,
      setupKey: "local-development-key",
    },
  });
  expect(signup.ok(), `Disposable owner signup returned HTTP ${signup.status()}`).toBe(true);
  const endpoint = new URL("/mcp", baseURL).href;
  const cookies = await context.cookies(endpoint);
  const cookie = cookies.map(({ name, value }) => `${name}=${value}`).join("; ");
  const client = new McpClient(endpoint, {
    fetch: (input, init) => fetch(input, { ...init, headers: { ...Object.fromEntries(new Headers(init?.headers)), cookie } }),
  });
  const session = await client.call<Session>("session_inspect");
  expect(session, "The installation needs an available managed worker").toMatchObject({
    managedBuilds: true, buildWorkerAvailable: true,
    can: { write: true, createTokens: true, projectBuild: true, projectBuildCancel: true, projectBuildRead: true },
  });
  return { client, id: session.ownerId };
}

const test = base.extend<{ owner: Owner; peerOwner: Owner }>({
  owner: async ({ context, baseURL }, use) => {
    await use(await signUpOwner(context, baseURL));
  },
  peerOwner: async ({ browser, baseURL }, use) => {
    const peer = await browser.newContext();
    try {
      await use(await signUpOwner(peer, baseURL));
    } finally {
      await peer.close();
    }
  },
});

function recipeFiles(delayMs: number): Record<string, string> {
  const pkg = { name: "console-case", version: "1.0.0" };
  return {
    "build.json": JSON.stringify({ version: 1, files: ["package.json", "package-lock.json", "compile.mjs"] }),
    "build/package.json": JSON.stringify({ ...pkg, scripts: { build: "node compile.mjs" } }),
    "build/package-lock.json": JSON.stringify({ ...pkg, lockfileVersion: 3, packages: { "": pkg } }),
    "build/compile.mjs": [
      'import { mkdir, readFile, writeFile } from "node:fs/promises";',
      'import { setTimeout } from "node:timers/promises";',
      'console.log("fixture stdout ready");',
      'console.error("fixture stderr ready");',
      `await setTimeout(${delayMs});`,
      'const page = await readFile("app/index.html", "utf8");',
      'await mkdir("dist", { recursive: true });',
      'await writeFile("dist/index.html", page.replace("Editable page", "Reviewed page"));',
      'await writeFile("dist/proof.txt", page);',
      'console.log("fixture page written");',
    ].join("\n"),
    "index.html": "<!doctype html><html><head><title>Build review</title></head><body><h1>Editable page A</h1></body></html>",
  };
}

async function project(owner: Owner, files: Record<string, string>) {
  const id = `build-${crypto.randomUUID()}`;
  const source: MiniAppProject = {
    id, slug: id, name: "Managed build", manifest: { version: 1, visibility: "public" },
    files, directories: Object.hasOwn(files, "build.json") ? ["build"] : [], updatedAt: Date.now(),
  };
  const upload = await owner.client.upload(new TextEncoder().encode(JSON.stringify(source)));
  try {
    expect(await owner.client.call("transfer_status", { transferId: upload.transferId })).toMatchObject({ complete: true, sha256: upload.sha256 });
    const created = await owner.client.call<{ sourcesRevision: number }>("project_create", {
      projectId: id, slug: id, name: source.name, manifest: source.manifest, sourcesTransferId: upload.transferId,
    });
    expect(await owner.client.call("project_inspect", { projectId: id })).toMatchObject({
      project: { id }, sourcesRevision: created.sourcesRevision,
    });
    const candidate = await freezeCandidate(source, { ownerId: owner.id, baseRevision: created.sourcesRevision, modules: {} });
    return { source, candidate, path: `/app/${id}` };
  } finally {
    await owner.client.cancel(upload.transferId);
  }
}

async function delegatedClient(owner: Owner, projectIds: string[]) {
  const credential = await owner.client.call<{ token: string; tokenId: string }>("token_create", {
    scopes: ["read", "write"], ttlSeconds: 600, projectIds,
  });
  const list = await owner.client.call<{ credentials: { tokenId: string }[] }>("tokens_list");
  expect(list.credentials.some(item => item.tokenId === credential.tokenId)).toBe(true);
  const client = new McpClient(owner.client.endpoint, { token: credential.token });
  expect(await client.call("session_inspect")).toMatchObject({
    browserSession: false, projectIds, can: { projectBuild: true, projectBuildRead: true, projectBuildCancel: true },
  });
  return client;
}

function rpc(response: Response, tool: string) {
  return new URL(response.url()).pathname === "/mcp"
    && response.request().postDataJSON()?.params?.name === tool;
}

async function admitted(response: Response): Promise<Job> {
  expect(response.ok(), `Build admission returned HTTP ${response.status()}`).toBe(true);
  const body = await response.json();
  expect(body.result?.isError, body.result?.content?.[0]?.text).toBeFalsy();
  const job = body.result?.structuredContent?.result;
  expect(job).toMatchObject({ buildId: expect.any(String), inputDigest: expect.stringMatching(/^[a-f0-9]{64}$/) });
  return job;
}

function buildConsole(page: Page) {
  return page.getByRole("dialog", { name: "Build console" });
}

function selectedBuild(page: Page) {
  return buildConsole(page).getByRole("region", { name: "Selected build" });
}

function logLine(page: Page, stream: string, marker: string) {
  return buildConsole(page).getByRole("region", { name: "Build log" }).getByRole("listitem")
    .filter({ has: page.getByText(stream, { exact: true }) }).filter({ hasText: marker });
}

async function startFromEditor(page: Page) {
  const console = buildConsole(page);
  if (!await console.isVisible()) await page.getByRole("button", { name: "Build console", exact: true }).click();
  const [response] = await Promise.all([
    page.waitForResponse(response => rpc(response, "project_build")),
    console.getByRole("button", { name: "Build", exact: true }).click(),
  ]);
  return admitted(response);
}

function read(client: McpClient, job: Job, after: number, waitMs = 0) {
  return client.call<LogPage>("project_build_read", { projectId: job.projectId, buildId: job.buildId, after, waitMs });
}

async function terminal(client: McpClient, job: Job, after = 0) {
  const events: Event[] = [];
  for (;;) {
    const page = await read(client, job, after, 5000);
    expect(page).toMatchObject({ buildId: job.buildId, candidateDigest: job.candidateDigest, inputDigest: job.inputDigest, truncated: false });
    for (const event of page.events) {
      expect(event).toMatchObject({ seq: ++after, buildId: job.buildId, candidateDigest: job.candidateDigest });
      events.push(event);
    }
    expect(page.nextCursor).toBe(after);
    if (page.result && after === page.result.lastSeq) {
      expect(events.filter(event => event.kind === "result")).toEqual([expect.objectContaining({ seq: after })]);
      return page.result;
    }
  }
}

test("both live streams survive closing the editor and resuming its cursor", async ({ owner, page, context }) => {
  const app = await project(owner, recipeFiles(20_000));
  await page.goto(app.path);
  const agent = await delegatedClient(owner, [app.source.id]);
  const job = await startFromEditor(page);
  expect(job.candidateDigest).toBe(app.candidate.candidateDigest);
  await expect(logLine(page, "stdout", "fixture stdout ready")).toBeVisible({ timeout: 120_000 });
  await expect(logLine(page, "stderr", "fixture stderr ready")).toBeVisible();
  const live = await read(agent, job, 0);
  expect(live.state).toBe("running");
  for (const stream of ["stdout", "stderr"]) {
    const output = live.events.filter(event => event.stream === stream).map(event => event.text).join("");
    expect(output).toContain(`fixture ${stream} ready`);
  }
  await page.close();
  const replay = await read(agent, job, 0);
  expect(replay.events.slice(0, live.events.length)).toEqual(live.events);
  const result = await terminal(agent, job, live.nextCursor);
  expect(result.status).toBe("succeeded");
  expect(await read(agent, job, result.lastSeq)).toMatchObject({ events: [], nextCursor: result.lastSeq, result });
  const reopened = await context.newPage();
  const resume = reopened.waitForRequest(request => new URL(request.url()).pathname === "/mcp"
    && request.postDataJSON()?.params?.name === "project_build_read"
    && request.postDataJSON()?.params?.arguments?.buildId === job.buildId
    && request.postDataJSON()?.params?.arguments?.after > 0);
  await reopened.goto(app.path);
  await resume;
  await expect(logLine(reopened, "stdout", "fixture page written")).toBeVisible();
});

test("cancel the running editor build while another MCP job completes with the editor closed", async ({ page, owner, peerOwner, context }) => {
  const slow = await project(owner, recipeFiles(60_000));
  const peer = await project(peerOwner, recipeFiles(25_000));
  const agent = await delegatedClient(owner, [slow.source.id]);
  const peerAgent = await delegatedClient(peerOwner, [peer.source.id]);
  const startPeer = {
    projectId: peer.source.id, baseRevision: peer.candidate.baseRevision,
    candidateDigest: peer.candidate.candidateDigest, mode: "production", requestId: crypto.randomUUID(),
  };
  await page.goto(slow.path);
  const job = await startFromEditor(page);
  await expect(logLine(page, "stderr", "fixture stderr ready")).toBeVisible({ timeout: 120_000 });
  await page.close();
  const other = await peerAgent.call<Job>("project_build", startPeer);
  expect(await peerAgent.call("project_build_read", {
    projectId: other.projectId, requestId: startPeer.requestId, after: 0,
  })).toMatchObject({ buildId: other.buildId, candidateDigest: other.candidateDigest });
  expect(await peerAgent.call("project_build", startPeer)).toMatchObject({ buildId: other.buildId });
  const reopened = await context.newPage();
  await reopened.goto(slow.path);
  await expect.poll(async () => (await read(peerAgent, other, 0)).state).toBe("running");
  const [cancellation] = await Promise.all([
    reopened.waitForResponse(response => rpc(response, "project_build_cancel")),
    buildConsole(reopened).getByRole("button", { name: "Cancel build", exact: true }).click(),
  ]);
  expect(cancellation.request().postDataJSON().params.arguments.buildId).toBe(job.buildId);
  await expect(selectedBuild(reopened).getByText("Cancelled", { exact: true })).toBeVisible();
  await reopened.close();
  const result = await terminal(agent, job);
  expect(result.status).toBe("cancelled");
  expect(result.buildRef).toBeUndefined();
  expect(await agent.call("project_build_cancel", { projectId: job.projectId, buildId: job.buildId })).toMatchObject({ buildId: job.buildId, state: "cancelled" });
  expect(await read(agent, job, result.lastSeq)).toMatchObject({ events: [], nextCursor: result.lastSeq, result });
  expect((await terminal(peerAgent, other)).status).toBe("succeeded");
});

test("the review origin and Deploy serve the bytes named by the editor's build", async ({ owner, page, context }) => {
  const app = await project(owner, recipeFiles(0));
  await page.goto(app.path);
  const job = await startFromEditor(page);
  let run = resumeProjectBuild(job);
  while (!run.result) run = await readProjectBuild(owner.client, run, { waitMs: 5000 });
  expect(run.result.status).toBe("succeeded");
  const artifact = await readProjectBuildArtifacts(owner.client, run);
  const reviewIdentity = {
    projectId: app.source.id, candidateDigest: job.candidateDigest,
    buildRef: run.result.buildRef,
  };
  const [response] = await Promise.all([
    page.waitForResponse(response => rpc(response, "project_build_review")),
    buildConsole(page).getByRole("button", { name: "Review", exact: true }).click(),
  ]);
  expect(response.request().postDataJSON().params.arguments).toMatchObject({
    ...reviewIdentity, reviewedArtifactDigest: artifact.artifactDigest,
  });
  const body = await response.json();
  expect(body.result?.isError, body.result?.content?.[0]?.text).toBeFalsy();
  const result = body.result.structuredContent.result;
  expect(result.reviewedArtifactDigest).toBe(artifact.artifactDigest);
  const url = new URL(result.url);
  expect(url.origin).not.toBe(new URL(page.url()).origin);
  expect(url.hostname).toMatch(/\.review\.localhost$/);
  const link = buildConsole(page).getByRole("link", { name: "Open page and Functions in a new tab" });
  await expect(link).toHaveAttribute("href", url.href);
  const [review] = await Promise.all([page.waitForEvent("popup"), link.click()]);
  await expect(review.getByRole("heading", { name: "Reviewed page A" })).toBeVisible();
  const asset = await review.evaluate(async () => {
    const response = await fetch("/proof.txt");
    return { status: response.status, bytes: Array.from(new Uint8Array(await response.arrayBuffer())) };
  });
  expect(asset).toEqual({ status: 200, bytes: Array.from(artifact.files["dist/proof.txt"]) });

  await buildConsole(page).getByRole("button", { name: "Close Build console", exact: true }).click();
  await page.getByRole("banner").getByRole("button", { name: "Deploy", exact: true }).click();
  const confirm = page.getByRole("dialog", { name: "Deploy Managed build", exact: true });
  await expect(confirm.getByText(artifact.artifactDigest, { exact: true })).toBeVisible();
  const [planned, applied] = await Promise.all([
    page.waitForResponse(response => rpc(response, "release_plan")),
    page.waitForResponse(response => rpc(response, "release_apply")),
    confirm.getByRole("button", { name: "Deploy public", exact: true }).click(),
  ]);
  expect(planned.request().postDataJSON().params.arguments).toMatchObject({
    ...reviewIdentity, reviewedArtifactDigest: artifact.artifactDigest,
    observedSourcesRevision: app.candidate.baseRevision,
  });
  const planBody = await planned.json();
  expect(planBody.result?.isError, planBody.result?.content?.[0]?.text).toBeFalsy();
  const plan = planBody.result.structuredContent.result;
  expect(plan).toMatchObject({ ...reviewIdentity, artifactDigest: artifact.artifactDigest, expectedSourcesRevision: app.candidate.baseRevision });
  expect(applied.request().postDataJSON().params.arguments.planId).toBe(plan.planId);

  const observed = await owner.client.call<{
    receipt: { id: string; projectId: string; artifactVersion: string; url: string };
    sourcesRevision: number;
  }>("release_read", { projectId: app.source.id, planId: plan.planId });
  expect(observed).toMatchObject({
    sourcesRevision: app.candidate.baseRevision + 1,
    receipt: { ...reviewIdentity, artifactDigest: artifact.artifactDigest, artifactVersion: expect.any(String) },
  });
  const { receipt, sourcesRevision } = observed;
  expect(await owner.client.call("project_inspect", { projectId: app.source.id })).toMatchObject({
    sourcesRevision,
    deployment: { id: receipt.id, projectId: receipt.projectId, url: receipt.url, artifactVersion: receipt.artifactVersion },
  });
  const published = page.getByRole("dialog", { name: "Managed build is published", exact: true });
  await expect(published.getByRole("link", { name: receipt.url })).toHaveAttribute("href", receipt.url);

  const deployment = await context.newPage();
  const deploymentUrl = new URL(receipt.url);
  expect(deploymentUrl.origin).not.toBe(url.origin);
  for (const [route, path] of [["/", "dist/index.html"], ["/proof.txt", "dist/proof.txt"]]) {
    const served = await deployment.goto(new URL(route, deploymentUrl).href);
    expect(served?.status()).toBe(200);
    expect(await served?.body()).toEqual(Buffer.from(artifact.files[path]));
  }
});

declare global {
  interface Window {
    delayedBuildRead: { held: Promise<void>; release: () => void; delivered: Promise<void> };
  }
}

test("a delayed success for A cannot review or replace the edited candidate B", async ({ owner, page }) => {
  const app = await project(owner, recipeFiles(1500));
  const a = app.candidate.candidateDigest;
  await page.addInitScript(candidateDigest => {
    const originalFetch = window.fetch.bind(window);
    const held = Promise.withResolvers<void>();
    const gate = Promise.withResolvers<void>();
    const delivered = Promise.withResolvers<void>();
    window.delayedBuildRead = { held: held.promise, release: gate.resolve, delivered: delivered.promise };
    window.fetch = async (input, init) => {
      const response = await originalFetch(input, init);
      if (typeof init?.body !== "string" || !init.body.includes('"project_build_read"')) return response;
      const body = await response.clone().json().catch(() => undefined);
      const buildPage = body?.result?.structuredContent?.result;
      if (buildPage?.candidateDigest === candidateDigest && buildPage?.result?.status === "succeeded") {
        held.resolve();
        await gate.promise;
        delivered.resolve();
      }
      return response;
    };
  }, a);
  await page.goto(app.path);
  const first = await startFromEditor(page);
  expect(first.candidateDigest).toBe(a);
  await page.evaluate(() => window.delayedBuildRead.held);
  const console = buildConsole(page);
  await console.getByRole("button", { name: "Close Build console", exact: true }).click();
  await page.getByRole("tab", { name: "Files", exact: true }).click();
  const picker = page.getByLabel("Open file");
  if (await picker.isVisible()) await picker.selectOption("index.html");
  else await page.getByRole("navigation", { name: "Project files" }).getByRole("button", { name: "index.html", exact: true }).click();
  const source = app.source.files["index.html"].replace("page A", "page B");
  const [saved] = await Promise.all([
    page.waitForResponse(response => rpc(response, "project_sources_save")),
    page.getByLabel("index.html code editor").fill(source),
  ]);
  expect(saved.ok(), `Source save returned HTTP ${saved.status()}`).toBe(true);
  const savedBody = await saved.json();
  expect(savedBody.result.isError).toBeFalsy();
  expect(await owner.client.call("project_sources_read", { projectId: app.source.id, metadataOnly: true })).toMatchObject({
    revision: savedBody.result.structuredContent.result.revision,
  });
  const second = await startFromEditor(page);
  expect(second.buildId).not.toBe(first.buildId);
  expect(second.candidateDigest).not.toBe(a);
  await page.evaluate(async () => {
    const delay = window.delayedBuildRead;
    delay.release();
    await delay.delivered;
  });
  const result = await terminal(owner.client, second);
  expect(result.status).toBe("succeeded");
  await expect(selectedBuild(page)).toContainText(second.candidateDigest);
  const [reviewed] = await Promise.all([
    page.waitForResponse(response => rpc(response, "project_build_review")),
    console.getByRole("button", { name: "Review", exact: true }).click(),
  ]);
  expect(reviewed.request().postDataJSON().params.arguments).toMatchObject({
    candidateDigest: second.candidateDigest, buildRef: result.buildRef, reviewedArtifactDigest: result.artifactDigest,
  });
  await console.getByRole("complementary", { name: "Build history" }).getByRole("button", { name: new RegExp(first.buildId) }).click();
  await expect(selectedBuild(page).getByText("Succeeded", { exact: true })).toBeVisible();
  await expect(selectedBuild(page)).toContainText("This build belongs to an earlier candidate.");
  await expect(console.getByRole("button", { name: "Review", exact: true })).toBeDisabled();
});

test("the web agent reads a failed build, corrects the source and builds a new candidate", async ({ owner, page }) => {
  const app = await project(owner, {
    "index.html": '<!doctype html><h1>Agent build</h1><script type="module" src="./app.js"></script>',
    "app.js": 'document.body.dataset.build = ;',
  });
  await page.goto(app.path);
  const first = await startFromEditor(page);
  const failed = await terminal(owner.client, first);
  expect(failed.status).toBe("failed");
  expect(failed.diagnostics.length).toBeGreaterThan(0);
  expect(failed.buildRef).toBeUndefined();
  await expect(selectedBuild(page).getByText("Failed", { exact: true })).toBeVisible();
  await expect(buildConsole(page).getByRole("region", { name: "Build diagnostics" })).toContainText(failed.diagnostics[0].message);

  const modelUrl = process.env.KONAE_TEST_MODEL_URL;
  if (!modelUrl) {
    test.skip(true, "Set KONAE_TEST_MODEL_URL to an Anthropic-compatible local inference server to run the correction.");
    return;
  }
  await buildConsole(page).getByRole("button", { name: "Close Build console", exact: true }).click();
  const origin = new URL(modelUrl);
  expect(["127.0.0.1", "localhost", "[::1]"]).toContain(origin.hostname);
  const modelToolResults = new Set<string>();
  const transport = new AbortController();
  const providerRoute = "https://api.anthropic.com/**";
  await page.route(providerRoute, async route => {
    const request = route.request();
    const browserOrigin = new URL(page.url()).origin;
    if (request.method() === "OPTIONS") {
      await route.fulfill({ status: 204, headers: {
        "access-control-allow-origin": browserOrigin,
        "access-control-allow-methods": "POST",
        "access-control-allow-headers": request.headers()["access-control-request-headers"] ?? "content-type",
      } });
      return;
    }
    const body = request.postDataJSON();
    for (const message of body.messages ?? []) {
      if (!Array.isArray(message.content)) continue;
      for (const block of message.content) {
        if (block.type === "tool_result") modelToolResults.add(JSON.stringify(block.content));
      }
    }
    try {
      const response = await fetch(new URL(new URL(request.url()).pathname, origin), {
        method: "POST",
        headers: {
          "anthropic-version": request.headers()["anthropic-version"] ?? "2023-06-01",
          "content-type": "application/json",
          "x-api-key": "synthetic-local-model",
        },
        body: request.postData(),
        redirect: "error",
        signal: AbortSignal.any([transport.signal, AbortSignal.timeout(120_000)]),
      });
      await route.fulfill({
        status: response.status,
        contentType: response.headers.get("content-type") ?? "application/json",
        headers: { "access-control-allow-origin": browserOrigin },
        body: Buffer.from(await response.arrayBuffer()),
      });
    } catch (error) {
      await route.abort().catch(() => undefined);
      if (!transport.signal.aborted) throw error;
    }
  });
  try {
    const describe = page.getByRole("tab", { name: "Describe", exact: true });
    if (await describe.isVisible()) await describe.click();
    await page.getByRole("button", { name: /Connect a model/ }).click();
    const settings = page.getByRole("dialog", { name: "Connect a model" });
    await settings.getByLabel("Model", { exact: true }).selectOption({ label: "Custom model id…" });
    await settings.getByLabel("Model ID", { exact: true }).fill(process.env.KONAE_TEST_MODEL_ID ?? "local-agent");
    await settings.getByLabel("Anthropic API key").fill("synthetic-local-model");
    await settings.getByRole("button", { name: "Save", exact: true }).click();
    const composer = page.getByRole("textbox", { name: "Message to agent" });
    const send = page.getByRole("button", { name: "Send", exact: true });
    const readArgs = JSON.stringify({ kind: "read", buildId: first.buildId });
    const editArgs = JSON.stringify({
      path: "/workspace/app.js",
      old_string: "document.body.dataset.build = ;",
      new_string: 'document.body.dataset.build = "fixed";',
    });
    await composer.fill(`Call build_candidate with ${readArgs} to inspect the failed build. Then call edit with ${editArgs}. Stop after the edit so I can check the proposal.`);
    await Promise.all([
      page.waitForResponse(response => rpc(response, "project_build_read")
        && response.request().postDataJSON().params.arguments.buildId === first.buildId, { timeout: 120_000 }),
      send.click(),
    ]);
    await expect(page.getByRole("button", { name: "Apply", exact: true })).toBeEnabled({ timeout: 120_000 });

    await composer.fill('Call build_candidate with exactly {"kind":"start"} using the current proposal. Omit buildId, after and waitMs on start. Then read that new build with its returned buildId and cursor and waitMs 15000 until you receive its terminal result.');
    const [nextBuild] = await Promise.all([
      page.waitForResponse(response => rpc(response, "project_build"), { timeout: 120_000 }),
      send.click(),
    ]);
    const second = await admitted(nextBuild);
    expect(second.buildId).not.toBe(first.buildId);
    expect(second.candidateDigest).not.toBe(first.candidateDigest);
    const success = await terminal(owner.client, second);
    expect(success.status).toBe("succeeded");
    const saved = await owner.client.call<{ sourcesTransfer: Transfer }>("project_build_read", {
      projectId: app.source.id, buildId: second.buildId, after: success.lastSeq, sources: true,
    });
    const corrected = JSON.parse(new TextDecoder().decode(await owner.client.download(saved.sourcesTransfer)));
    expect(corrected.files["app.js"]).toMatch(/document\.body\.dataset\.build\s*=\s*["']fixed["']/);
    await expect.poll(() => [...modelToolResults].some(result => result.includes(first.buildId) && result.includes("failed"))).toBe(true);
    await expect.poll(() => [...modelToolResults].some(result => result.includes(second.buildId) && result.includes("succeeded")), { timeout: 120_000 }).toBe(true);
    await expect(page.getByRole("button", { name: "Stop", exact: true })).toBeHidden({ timeout: 120_000 });
  } finally {
    transport.abort();
    await page.unrouteAll({ behavior: "wait" });
  }
});
