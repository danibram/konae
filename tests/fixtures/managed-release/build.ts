import { expect } from "bun:test";
import { mkdir, mkdtemp, writeFile } from "node:fs/promises";
import path from "node:path";
import identityCase from "../../../kernel-rs/kernel/src/build-identity-case.json";
import { freezeCandidate, inputDigest, type CandidateProject } from "../../../src/deployments/source-digest-identity";
import { FUNCTIONS_ABI, serverFolderEntries, type FunctionsManifest } from "../../../src/kernel/functions";
import { readProjectBuild, readProjectBuildArtifacts, startProjectBuild } from "../../../src/mcp/project-build";
import type { Kernel } from "../../kernel-harness";

const manifest: FunctionsManifest = { version: 1, functions: {
  member: { entry: "functions/member.js", mount: "/api/member", methods: ["GET"], access: "authenticated", actions: [] },
} };

export function projectFixture(id: string, marker: string, handler?: string): CandidateProject {
  return {
    id, name: "Managed release", slug: id.replaceAll("_", "-"), manifest: { version: 1, visibility: "public" },
    directories: [], updatedAt: 1,
    initialSettings: { modules: { actions: { on: true }, auth: { on: true }, ...(handler ? { functions: { on: true } } : {}) } },
    files: {
      "index.html": `<!doctype html><title>${marker}</title><main>${marker}</main>`,
      "schema.sql": "CREATE TABLE IF NOT EXISTS notes(title TEXT NOT NULL, owner TEXT NOT NULL);",
      "actions.json": JSON.stringify({ version: 1, actions: {
        "notes.add": { kind: "mutation", access: "authenticated", statement: "INSERT INTO notes(title,owner) VALUES(?1,?2)", bindings: [
          { source: "input", key: "title", type: "string", maxLength: 80 }, { source: "actor", field: "id" },
        ] },
        "notes.list": { kind: "query", access: "authenticated", statement: "SELECT title FROM notes WHERE owner=?1 ORDER BY title LIMIT 30", bindings: [{ source: "actor", field: "id" }] },
      } }),
      ...(handler ? { "functions.json": JSON.stringify(manifest), "functions/member.js": handler } : {}),
    },
  };
}

export async function inspect(kernel: Kernel, projectId: string) {
  return kernel.owner.call<{ revision: number; sourcesRevision: number; deployment: { artifactVersion: string; hostname: string } | null }>("project_inspect", { projectId });
}

export async function create(kernel: Kernel, project: CandidateProject) {
  await kernel.owner.call("project_create", { projectId: project.id, name: project.name, manifest: project.manifest });
  expect(await inspect(kernel, project.id)).toMatchObject({ sourcesRevision: 0, deployment: null });
}

export async function save(kernel: Kernel, project: CandidateProject, expectedRevision: number) {
  const upload = await kernel.owner.upload(new TextEncoder().encode(JSON.stringify(project)), project.id);
  try {
    expect(await kernel.owner.call("transfer_status", { transferId: upload.transferId })).toMatchObject({ complete: true, sha256: upload.sha256 });
    await kernel.owner.call("project_sources_save", { projectId: project.id, transferId: upload.transferId, expectedRevision });
    const read = await kernel.owner.call<{ revision: number; transfer: typeof upload }>("project_sources_read", { projectId: project.id });
    expect(read.revision).toBe(expectedRevision + 1);
    expect(JSON.parse(new TextDecoder().decode(await kernel.owner.download(read.transfer))).files).toEqual(project.files);
    return read.revision;
  } finally { await kernel.owner.cancel(upload.transferId); }
}

let fixtureBinary: string;

export async function compileRegistryFixture() {
  const process = Bun.spawn(["cargo", "test", "--offline", "--manifest-path", "kernel-rs/Cargo.toml", "-p", "konae", "--bin", "konae", "--no-run", "--message-format=json-render-diagnostics"], { stderr: "inherit", stdout: "pipe" });
  const output = await new Response(process.stdout).text();
  expect(await process.exited).toBe(0);
  for (const line of output.trim().split("\n")) {
    const item = JSON.parse(line);
    if (item.target?.name === "konae" && item.profile?.test && item.executable) fixtureBinary = item.executable;
  }
  expect(fixtureBinary).toBeTruthy();
}

async function register(kernel: Kernel, output?: string, buildId?: string) {
  const command = Bun.spawn([fixtureBinary, "builds::managed_release_fixture::register_fixture_output", "--ignored", "--exact", "--nocapture"], {
    env: { CI6_FIXTURE_INSTALLATION: kernel.data, CI6_FIXTURE_OUTPUT: output ?? "", CI6_FIXTURE_BUILD_ID: buildId ?? "" },
    stdout: "pipe", stderr: "inherit",
  });
  const result = await new Response(command.stdout).text();
  if (await command.exited !== 0 || !result.includes("1 passed")) throw Error(result);
}

export async function reviewed(kernel: Kernel, project: CandidateProject, assets?: Uint8Array) {
  const session = await kernel.owner.call<{ ownerId: string }>("session_inspect");
  expect(session).toMatchObject({ managedBuilds: true, can: { projectBuild: true, projectBuildRead: true, publish: true } });
  const current = await inspect(kernel, project.id);
  let modules = {};
  if (current.deployment) {
    const read = await kernel.owner.call<{ modules: Record<string, { state: { on: boolean } }> }>("modules_read", { projectId: project.id });
    modules = Object.fromEntries(Object.entries(read.modules).map(([name, value]) => [name, value.state]));
  }
  const candidate = await freezeCandidate(project, { ownerId: session.ownerId, modules, baseRevision: current.sourcesRevision });
  await register(kernel);
  let run = await startProjectBuild(kernel.owner, { projectId: project.id, snapshot: project, assets, baseRevision: current.sourcesRevision,
    candidateDigest: candidate.candidateDigest, requestId: crypto.randomUUID() });
  expect(run.inputDigest).toBe(await inputDigest(candidate, identityCase.profile));
  const output = await mkdtemp(path.join(path.dirname(kernel.data), "fixture-output-"));
  await mkdir(path.join(output, "dist"));
  await writeFile(path.join(output, "dist/index.html"), project.files["index.html"]);
  for (const [file, contents] of Object.entries(project.files)) {
    if (!file.startsWith("public/")) continue;
    const target = path.join(output, "dist", file.slice("public/".length));
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, contents);
  }
  const handler = project.files["functions/member.js"];
  if (handler) {
    await mkdir(path.join(output, "server"));
    for (const entry of await serverFolderEntries({ version: 1, abi: FUNCTIONS_ABI, manifest, bundles: { member: handler } })) {
      await writeFile(path.join(output, entry.path), entry.contents);
    }
  }
  await register(kernel, output, run.buildId);
  do {
    const before = run.cursor;
    run = await readProjectBuild(kernel.owner, run);
    expect(run.cursor).toBeGreaterThan(before);
  } while (!run.result);
  const result = run.result;
  if (result.status !== "succeeded" || !result.buildRef) throw Error(JSON.stringify(result));
  const artifacts = await readProjectBuildArtifacts(kernel.owner, run);
  expect(new TextDecoder().decode(artifacts.files["dist/index.html"])).toBe(project.files["index.html"]);
  return { args: { projectId: project.id, buildRef: result.buildRef, candidateDigest: candidate.candidateDigest,
    reviewedArtifactDigest: artifacts.artifactDigest, observedSourcesRevision: current.sourcesRevision },
    identity: { buildRef: result.buildRef, candidateDigest: candidate.candidateDigest, inputDigest: run.inputDigest, artifactDigest: artifacts.artifactDigest },
    artifacts };
}
