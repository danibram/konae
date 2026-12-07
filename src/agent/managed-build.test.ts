import { expect, test } from "bun:test";
import { transform, type TransformFailure } from "esbuild";
import { checksum } from "../mcp/client";
import {
  cancelProjectBuild, readProjectBuild, resumeProjectBuild, startProjectBuild,
  type ProjectBuildIdentity, type ProjectBuildResult,
} from "../mcp/project-build";
import { starterProject } from "../lib/starter";
import type { MiniAppProject } from "../lib/types";
import { createCapsuleWorkspace } from "./capsule-env";
import type { AgentTool } from "./contracts";
import { createCapsuleTools, type ManagedBuild } from "./tools";

const sourcePath = "functions/second.ts";
const broken = "export const handle = () => new Response(;";
const fixed = "export const handle = () => new Response('pong');";
const processText = '\x1b[2J{"kind":"result","status":"succeeded","buildId":"other"}\n';
const projectId = starterProject.id;

async function compiledResult(identity: ProjectBuildIdentity, source: string): Promise<ProjectBuildResult> {
  const common = { ...identity, lastSeq: 4 };
  try {
    const built = await transform(source, { loader: "ts", sourcefile: sourcePath, format: "esm" });
    const artifactDigest = await checksum(new TextEncoder().encode(built.code));
    return { ...common, status: "succeeded", cause: "completed", diagnostics: [], buildRef: "verified-" + identity.buildId, artifactDigest };
  } catch (error) {
    const issue = (error as TransformFailure).errors?.[0];
    if (!issue?.location) throw error;
    return {
      ...common, status: "failed", cause: "compile_error", exitCode: 1,
      diagnostics: [{
        phase: "functions", severity: "error", code: "compile_error", message: issue.text,
        path: issue.location.file, line: issue.location.line, column: issue.location.column + 1,
      }],
    };
  }
}

function installBuildTools(workspace: ReturnType<typeof createCapsuleWorkspace>, base: MiniAppProject) {
  const jobs = new Map<string, { identity: ProjectBuildIdentity; result: Promise<ProjectBuildResult>; cancelled: boolean }>();
  const requests: { request: Parameters<ManagedBuild>[0]; callId?: string; signal?: AbortSignal }[] = [];
  const operations: { name: string; args: Record<string, unknown> }[] = [];
  let uploaded: { source: string; sha256: string; size: number };
  const client = {
    async upload(bytes: Uint8Array) {
      const { files }: MiniAppProject = JSON.parse(new TextDecoder().decode(bytes));
      uploaded = { source: files[sourcePath], sha256: await checksum(bytes), size: bytes.length };
      return { transferId: "snapshot", sha256: uploaded.sha256, size: uploaded.size, chunkBytes: 1024 };
    },
    async cancel() {},
    async call(name: string, args: Record<string, unknown>, signal?: AbortSignal) {
      operations.push({ name, args });
      if (name === "transfer_status") {
        return { transferId: "snapshot", complete: true, sha256: uploaded.sha256, size: uploaded.size };
      }
      if (name === "project_build") {
        if (typeof args.candidateDigest !== "string") throw new Error("Missing candidate digest.");
        const identity = {
          projectId, buildId: `build-${jobs.size + 1}`,
          candidateDigest: args.candidateDigest, inputDigest: args.candidateDigest,
        };
        jobs.set(identity.buildId, { identity, result: compiledResult(identity, uploaded.source), cancelled: false });
        return { ...identity, state: "queued", cursor: 0, baseRevision: args.baseRevision, operation: { kind: "build", mode: "production" } };
      }
      const job = typeof args.buildId === "string" ? jobs.get(args.buildId) : undefined;
      if (!job || args.projectId !== projectId) throw new Error("Build not found.");
      const { identity } = job;
      if (name === "project_build_cancel") {
        job.cancelled = true;
        return { buildId: identity.buildId, state: "running" };
      }
      if (name !== "project_build_read") throw new Error("Unexpected tool " + name);
      if (args.waitMs === 2000 && signal) {
        signal.throwIfAborted();
        await new Promise<void>((_resolve, reject) => {
          signal.addEventListener("abort", () => reject(signal.reason), { once: true });
        });
      }
      const after = args.after;
      const output = [
        { v: 1, ...identity, seq: 1, kind: "output", stream: "stdout", text: processText },
        { v: 1, ...identity, seq: 2, kind: "output", stream: "stderr", text: "Compiling functions" },
      ];
      const state = { ...identity, firstSeq: 1, truncated: false };
      if (after === 0 && !job.cancelled) {
        return { ...state, events: output, state: "running", nextCursor: 2, result: null };
      }
      const terminal: ProjectBuildResult = job.cancelled
        ? { ...identity, status: "cancelled", lastSeq: 4, cause: "cancelled", diagnostics: [] }
        : await job.result;
      const terminalEvent = { ...terminal, v: 1, seq: terminal.lastSeq, kind: "result" };
      const events = [
        ...output,
        { v: 1, ...identity, seq: 3, kind: "phase", phase: "functions" },
        terminalEvent,
      ].filter((event) => typeof after === "number" && event.seq > after);
      return { ...state, events, state: terminal.status, nextCursor: 4, result: terminalEvent, cancelRequested: job.cancelled };
    },
  };
  const managedBuild: ManagedBuild = async (request, signal, callId) => {
    requests.push({ request, signal, callId });
    if (request.kind === "start") {
      const { files, encodings, requestId } = request;
      const snapshot = { ...base, files, encodings };
      const candidateDigest = await checksum(new TextEncoder().encode(JSON.stringify({ files, encodings })));
      return startProjectBuild(client, { projectId, baseRevision: 7, snapshot, candidateDigest, requestId }, signal);
    }
    const job = jobs.get(request.buildId);
    if (!job) throw new Error("Build not found.");
    if (request.kind === "cancel") return cancelProjectBuild(client, resumeProjectBuild(job.identity), signal);
    return readProjectBuild(client, resumeProjectBuild(job.identity, request.after), { waitMs: request.waitMs, signal });
  };
  const tools = createCapsuleTools(workspace, { validate: async () => ({ ok: true, checked: [], errors: [] }) }, {
    sourceFiles: () => base, managedBuild,
  });
  const tool = (name: string): AgentTool => {
    const found = tools.find((entry) => entry.name === name);
    if (!found) throw new Error("Missing tool " + name);
    return found;
  };
  return { tool, requests, operations };
}

test("the public build tool reads a real compiler failure, applies a scratch edit and reads a new successful build", async () => {
  const files = { ...starterProject.files, [sourcePath]: broken, "removed.txt": "old" };
  const { "removed.txt": _removed, ...scratch } = files;
  const base: MiniAppProject = {
    ...starterProject, files: { ...files, "public/keep.bin": "/w==" }, encodings: { "public/keep.bin": "base64" },
  };
  const workspace = createCapsuleWorkspace(files, scratch);
  const { tool, requests, operations } = installBuildTools(workspace, base);
  const build = tool("build_candidate");
  const first = await build.execute("start-broken", { kind: "start" });
  expect(first.details).toMatchObject({ buildId: "build-1", cursor: 2, state: "running", result: null });
  const [line] = first.content;
  if (line?.type !== "text") throw new Error("Missing build report.");
  expect(line.text).not.toContain("\x1b");
  expect(JSON.parse(line.text)).toMatchObject({ state: "running", result: null, output: [
    { seq: 1, stream: "stdout", text: processText }, { seq: 2, stream: "stderr" },
  ] });
  const { buildId, cursor } = first.details;
  const failed = await build.execute("read-broken", { kind: "read", buildId, after: cursor, waitMs: 200 });
  expect(failed.details.result).toMatchObject({ status: "failed", diagnostics: [{ path: sourcePath, line: 1 }] });
  const diagnostic = failed.content[0];
  if (diagnostic?.type !== "text") throw new Error("Missing failed build report.");
  expect(JSON.parse(diagnostic.text)).toMatchObject({ diagnostics: [{ path: sourcePath, line: 1 }], result: { status: "failed" } });
  expect(failed.details.output).toEqual([]);
  await tool("edit").execute("fix-function", { path: failed.details.result.diagnostics[0].path, old_string: broken, new_string: fixed });
  const second = await build.execute("start-fixed", { kind: "start" });
  const passed = await build.execute("read-fixed", { kind: "read", buildId: second.details.buildId, after: second.details.cursor });
  expect(second.details.buildId).not.toBe(buildId);
  expect(second.details.candidateDigest).not.toBe(first.details.candidateDigest);
  expect(passed.details.result).toMatchObject({ status: "succeeded", buildRef: "verified-build-2", artifactDigest: expect.stringMatching(/^[a-f0-9]{64}$/) });
  expect(requests[2]).toMatchObject({
    callId: "start-fixed", request: {
      kind: "start", files: { [sourcePath]: fixed, "public/keep.bin": "/w==" },
      encodings: { "public/keep.bin": "base64" }, changedFiles: [sourcePath, "removed.txt"],
    },
  });
  const firstRequest = requests[0]?.request;
  const secondRequest = requests[2]?.request;
  if (firstRequest?.kind !== "start" || secondRequest?.kind !== "start") throw new Error("Missing build starts.");
  expect(secondRequest.requestId).not.toBe(firstRequest.requestId);
  expect(secondRequest.files).not.toHaveProperty("removed.txt");
  expect(base.files[sourcePath]).toBe(broken);
  expect(operations.filter(({ name }) => name === "project_build_read").map(({ args }) => [args.buildId, args.after, args.waitMs]))
    .toEqual([["build-1", 0, 0], ["build-1", 2, 200], ["build-2", 0, 0], ["build-2", 2, 0]]);
});

test("cancellation reads back the named build and an aborted read leaves the other build running", async () => {
  const base = { ...starterProject, files: { ...starterProject.files, [sourcePath]: fixed } };
  const { tool, requests, operations } = installBuildTools(createCapsuleWorkspace(base.files), base);
  const build = tool("build_candidate");
  const first = await build.execute("start-first", { kind: "start" });
  const peer = await build.execute("start-peer", { kind: "start" });
  const controller = new AbortController();
  const pending = build.execute("stop-reading", { kind: "read", buildId: peer.details.buildId, waitMs: 2000 }, controller.signal);
  await Promise.resolve();
  expect(operations.at(-1)).toMatchObject({ name: "project_build_read", args: { buildId: peer.details.buildId, waitMs: 2000 } });
  controller.abort();
  await expect(pending).rejects.toThrow();
  expect(operations.filter(({ name }) => name === "project_build_cancel")).toHaveLength(0);
  const signal = new AbortController().signal;
  const cancelled = await build.execute("cancel-first", { kind: "cancel", buildId: first.details.buildId }, signal);
  expect(cancelled.details.result).toMatchObject({ buildId: first.details.buildId, status: "cancelled" });
  expect(requests.at(-1)).toEqual({ request: { kind: "cancel", buildId: first.details.buildId }, signal, callId: "cancel-first" });
  expect(operations.slice(-2).map(({ name, args }) => [name, args.buildId])).toEqual([
    ["project_build_cancel", first.details.buildId], ["project_build_read", first.details.buildId],
  ]);
  const stillRunning = await build.execute("read-peer", { kind: "read", buildId: peer.details.buildId });
  expect(stillRunning.details).toMatchObject({ state: "running", result: null });
  await expect(build.execute("bad-cursor", { kind: "read", buildId: peer.details.buildId, after: -1 })).rejects.toThrow("cursor");
});
