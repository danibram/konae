import { expect, test } from "bun:test";
import type { MiniAppProject } from "../lib/types";
import { checksum, decodeBase64, encodeBase64, McpClient } from "./client";
import {
  applyProjectBuildPage, cancelProjectBuild, editProjectDependencies, lookupProjectBuild, ProjectBuildReadError,
  readProjectBuild, readProjectBuildArtifacts, readProjectBuildLogPage, readProjectBuildSources, readProjectDependencyDiff,
  restoreProjectBuild, resumeProjectBuild, startProjectBuild,
} from "./project-build";

const id = {
  projectId: "project-a", buildId: "build-a",
  inputDigest: "a".repeat(64), candidateDigest: "b".repeat(64),
};
const operation = { kind: "build", mode: "production" };
const admission = { ...id, cursor: 0, state: "queued", baseRevision: 7, operation };
const encoder = new TextEncoder();
const json = (value: unknown) => encoder.encode(JSON.stringify(value));
const event = (seq: number, kind: string, fields: object) => ({
  v: 1, buildId: id.buildId, candidateDigest: id.candidateDigest, seq, kind, ...fields,
});
const output = (seq: number, stream = "stdout", text = "text") => event(seq, "output", { stream, text });
const result = (seq: number, status: string, fields: object = {}) => ({
  ...event(seq, "result", { status, cause: "completed", inputDigest: id.inputDigest, lastSeq: seq, ...fields }),
  status,
});
const page = (events: { seq: number }[], options: object = {}) => ({
  ...id, firstSeq: 1, nextCursor: events.at(-1)?.seq ?? 0, truncated: false, state: "running",
  events, ...options,
});
const terminalPage = (terminal: ReturnType<typeof result>, events: { seq: number }[] = [terminal]) =>
  page(events, { nextCursor: events.at(-1)?.seq ?? terminal.seq, state: terminal.status, result: terminal });

test("replays an overlapping page, records only unread lost sequences, and keeps process text as data", () => {
  const claimed = '\x1b[2J{"kind":"result","status":"succeeded","buildId":"spoof"}<b>';
  const queued = resumeProjectBuild(id);
  const first = page([event(1, "phase", { phase: "web" }), output(2, "stdout", claimed)]);
  const running = applyProjectBuildPage(queued, first);
  expect(running).toMatchObject({ cursor: 2, phase: "web", result: null, output: [{ seq: 2, stream: "stdout", text: claimed }] });
  expect(applyProjectBuildPage(running, first, 0)).toEqual(running);
  const rotated = page([output(5, "stderr", "compiler still running")], {
    firstSeq: 5, truncated: true, lost: { from: 2, to: 4 },
  });
  const resumed = applyProjectBuildPage(running, rotated, 1);
  expect(resumed.gaps).toEqual([{ from: 3, to: 4 }]);
  expect(resumed.output.map(line => line.seq)).toEqual([2, 5]);
  expect(applyProjectBuildPage(resumed, rotated, 1)).toEqual(resumed);
  expect(queued.cursor).toBe(0);
  expect(running.gaps).toEqual([]);
});

test("rejects foreign identities, cursor violations and undeclared gaps before changing the run", () => {
  const run = resumeProjectBuild(id);
  for (const invalid of [
    page([output(1)], { projectId: "other-project" }),
    page([output(1)], { inputDigest: "c".repeat(64) }),
    page([{ ...output(1), buildId: "other-build" }]),
    page([{ ...output(1), candidateDigest: "c".repeat(64) }]),
    page([output(1), output(1)]),
    page([output(1), output(3)]),
    page([output(2)]),
    page([output(2)], { firstSeq: 2 }),
    page([output(2)], { firstSeq: 2, truncated: true, lost: { from: 2, to: 2 } }),
    page([output(1)], { nextCursor: 3 }),
    page([], { nextCursor: 1 }),
    page([output(1, "stdin")]),
  ]) {
    expect(() => applyProjectBuildPage(run, invalid)).toThrow("Invalid project build response");
    expect(run.cursor).toBe(0);
    expect(run.output).toEqual([]);
  }
});

test("bounds the saved console and rejects oversize event pages", () => {
  const first = Array.from({ length: 64 }, (_, n) => output(n + 1));
  const run = applyProjectBuildPage(resumeProjectBuild(id), page(first));
  expect(run.output.map(line => line.seq)).toEqual(first.slice(-32).map(line => line.seq));
  const text = "🦊".repeat(2048);
  const updated = applyProjectBuildPage(run, page([output(65, "stderr", text), output(66, "stdout", text)]));
  expect(updated.output.map(line => line.seq)).toEqual([65, 66]);
  expect(() => applyProjectBuildPage(updated, page([output(67, "stdout", text + "x")]))).toThrow("output chunk");
  const large = Array.from({ length: 9 }, (_, n) => output(n + 67, "stdout", text));
  expect(() => applyProjectBuildPage(updated, page(large))).toThrow("page size");
  const tooMany = Array.from({ length: 129 }, (_, n) => output(n + 67));
  expect(() => applyProjectBuildPage(updated, page(tooMany))).toThrow("page size");
});

test("reads every output entry in a historical page without changing the saved tail", async () => {
  const text = "a".repeat(8192);
  const events = [output(1, "stdout", text), output(2, "stderr", text), output(3, "stdout", text)];
  const response = page(events);
  const run = applyProjectBuildPage(resumeProjectBuild(id), response);
  const client = {
    async call(tool: string, args: { after: number }) {
      expect(tool).toBe("project_build_read");
      expect(args.after).toBe(0);
      return response;
    },
  };
  const historical = await readProjectBuildLogPage(client, run, 0);
  expect(historical.cursor).toBe(3);
  expect(historical.output.map(line => line.seq)).toEqual([1, 2, 3]);
  expect(run.output.map(line => line.seq)).toEqual([2, 3]);
});

test("keeps a bounded diagnostic tail with valid source paths and positions", () => {
  const long = "broken ".repeat(550);
  const events = Array.from({ length: 10 }, (_, n) => event(n + 1, "diagnostic", {
    phase: "web", severity: "error", code: "TS1005", message: long, path: "components/card:detail.tsx", line: n + 1,
  }));
  const run = applyProjectBuildPage(resumeProjectBuild(id), page(events));
  expect(run.diagnostics.map(item => item.line)).toEqual([7, 8, 9, 10]);
  expect(() => applyProjectBuildPage(run, page([{ ...events[0]!, seq: 11, path: "../outside.ts" }]))).toThrow("diagnostic source path");
});

test("reads pending pages before exposing a unique terminal", () => {
  const terminal = result(3, "failed", { cause: "compile_failed", diagnostics: [{
    phase: "functions", severity: "error", code: "TS1005", message: "Expected a token.", path: "functions/ping.ts", line: 2, column: 8,
  }] });
  const running = applyProjectBuildPage(resumeProjectBuild(id), terminalPage(terminal, [output(1), output(2)]));
  expect(running).toMatchObject({ cursor: 2, state: "failed", result: null });
  const done = applyProjectBuildPage(running, terminalPage(terminal));
  expect(done.result).toMatchObject({ status: "failed", lastSeq: 3, diagnostics: [{ line: 2, column: 8 }] });
  expect(applyProjectBuildPage(done, terminalPage(terminal), 2)).toEqual(done);
  expect(() => applyProjectBuildPage(running, terminalPage({ ...terminal, cause: "another_cause" }))).toThrow("Conflicting terminal");
  expect(() => applyProjectBuildPage(running, terminalPage(terminal, [output(3)]))).toThrow("terminal sequence");
  expect(() => applyProjectBuildPage(running, terminalPage(terminal, [terminal, output(4)]))).toThrow("terminal sequence");
  expect(() => applyProjectBuildPage(running, terminalPage(terminal, [result(3, "cancelled")]))).toThrow("Conflicting terminal");
  expect(() => applyProjectBuildPage(resumeProjectBuild(id), page([result(1, "failed")]))).toThrow("Unexpected terminal");
  expect(() => applyProjectBuildPage(running, page([], { state: "failed", result: terminal, nextCursor: 2 }))).toThrow("omitted pending");
});

test("rehydrates a console at the terminal cursor through one exclusive reread", async () => {
  const terminal = result(2, "cancelled");
  const done = applyProjectBuildPage(resumeProjectBuild(id), terminalPage(terminal, [output(1), terminal]));
  const stored = JSON.parse(JSON.stringify(done));
  const run = restoreProjectBuild(stored);
  expect(run.result).toBeNull();
  expect(run.output).toEqual(done.output);
  expect(() => restoreProjectBuild({ ...stored, cursor: 0 })).toThrow("exceeds its cursor");
  expect(() => restoreProjectBuild({ ...stored, candidateDigest: "old" })).toThrow("candidateDigest");
  const afters: number[] = [];
  const client = {
    async call(_tool: string, args: { after: number }) {
      afters.push(args.after);
      return args.after >= 2 ? { ...terminalPage(terminal, []), nextCursor: args.after } : terminalPage(terminal);
    },
  };
  expect(await readProjectBuild(client, run)).toEqual(done);
  expect(afters).toEqual([2, 1]);
  await expect(readProjectBuild(client, resumeProjectBuild(id, 3))).rejects.toThrow("terminal sequence");
});

type Args = Record<string, unknown>;
type Handler = (name: string, args: Args, signal?: AbortSignal | null) => Promise<unknown> | unknown;

class Refused extends Error {}

function mcp(handler: Handler) {
  const calls: { name: string; args: Args }[] = [];
  const fetcher: typeof fetch = Object.assign(async (_url: RequestInfo | URL, init?: RequestInit) => {
    const request = JSON.parse(String(init?.body));
    const reply = (result: unknown) => Response.json({ jsonrpc: "2.0", id: request.id, result });
    if (request.method === "initialize") return reply({ protocolVersion: "2025-11-25" });
    if (request.method === "notifications/initialized") return new Response(null, { status: 202 });
    const name: string = request.params.name;
    const args: Args = request.params.arguments;
    calls.push({ name, args });
    try {
      return reply({ structuredContent: { result: await handler(name, args, init?.signal) } });
    } catch (error) {
      if (!(error instanceof Refused)) throw error;
      return reply({ isError: true, content: [{ type: "text", text: error.message }] });
    }
  }, { preconnect: fetch.preconnect });
  return { calls, client: new McpClient("/mcp", { fetch: fetcher }) };
}

const snapshot: MiniAppProject = {
  id: id.projectId, name: "Fixture", slug: "fixture", directories: ["public"],
  manifest: { version: 1, visibility: "private" }, updatedAt: 1,
  files: { "index.html": "<p>Hi</p>", "public/raw.bin": "/w==" },
  encodings: { "public/raw.bin": "base64" },
};
const start = { projectId: id.projectId, baseRevision: 7, candidateDigest: id.candidateDigest, requestId: "original-key", snapshot };

function uploads(handler: Handler, { wrongChecksum = false } = {}) {
  const buffer: number[] = [];
  let size: unknown;
  let sha256: unknown;
  let complete = false;
  return mcp((name, args, signal) => {
    switch (name) {
      case "transfer_begin":
        expect(args.projectId).toBe(id.projectId);
        size = args.size;
        sha256 = args.sha256;
        return { transferId: "snapshot", size, sha256, chunkBytes: 96 };
      case "transfer_write":
        expect(args.transferId).toBe("snapshot");
        expect(args.offset).toBe(buffer.length);
        buffer.push(...decodeBase64(String(args.data)));
        return { nextOffset: buffer.length };
      case "transfer_complete":
        expect(JSON.parse(new TextDecoder().decode(new Uint8Array(buffer)))).toEqual(snapshot);
        complete = true;
        return { ok: true };
      case "transfer_status":
        return { transferId: "snapshot", size, sha256: wrongChecksum ? "f".repeat(64) : sha256, complete };
      case "transfer_cancel":
        expect(args.transferId).toBe("snapshot");
        return { ok: true };
      default:
        return handler(name, args, signal);
    }
  });
}

test("uploads the full snapshot, confirms its bytes, and reads the job back", async () => {
  const { client, calls } = uploads((name, args) => {
    if (name === "project_build") {
      expect(args).toEqual({
        projectId: id.projectId, baseRevision: 7, sourcesTransferId: "snapshot", candidateDigest: id.candidateDigest,
        mode: "production", requestId: "original-key",
      });
      return admission;
    }
    expect(name).toBe("project_build_read");
    expect(args).toEqual({ projectId: id.projectId, buildId: id.buildId, after: 0, waitMs: 0 });
    return page([event(1, "phase", { phase: "queued" })], { state: "queued" });
  });
  expect(await startProjectBuild(client, start)).toMatchObject({ ...id, cursor: 1, phase: "queued" });
  expect(calls.slice(-4).map(call => call.name)).toEqual(["transfer_status", "project_build", "project_build_read", "transfer_cancel"]);
  expect(calls[0]?.args.sha256).toBe(await checksum(json(snapshot)));
});

test("refuses a mismatched upload and cleans up without admission", async () => {
  const { client, calls } = uploads(() => { throw new Error("Unexpected admission"); }, { wrongChecksum: true });
  await expect(startProjectBuild(client, start)).rejects.toThrow("transfer read-back mismatch");
  expect(calls.some(call => call.name === "project_build")).toBe(false);
  expect(calls.at(-1)?.name).toBe("transfer_cancel");
});

test("checks the request key before replaying a lost admission with exactly the original inputs", async () => {
  let writes = 0;
  const { client, calls } = uploads((name, args) => {
    if (name === "project_build") {
      if (++writes === 1) throw new TypeError("Socket closed after admission");
      return admission;
    }
    if (args.requestId) return page([output(1)], admissionFields);
    return page([output(2)], admissionFields);
  });
  const run = await startProjectBuild(client, start);
  expect(run).toMatchObject({ ...id, cursor: 2, output: [{ seq: 1 }, { seq: 2 }] });
  const steps = calls.filter(call => call.name.startsWith("project_build"));
  expect(steps.map(call => call.name)).toEqual(["project_build", "project_build_read", "project_build", "project_build_read"]);
  expect(steps[0]?.args).toEqual(steps[2]?.args);
  expect(steps[1]?.args).toEqual({ projectId: id.projectId, requestId: "original-key", after: 0, waitMs: 0 });
});

const admissionFields = { baseRevision: 7, operation };

test("a missing lookup can retry but a reused key with a different context is refused", async () => {
  let writes = 0;
  const missing = uploads((name, args) => {
    if (name === "project_build") {
      if (++writes === 1) throw new TypeError("Disconnected");
      return admission;
    }
    if (args.requestId) throw new Refused("Build not found or expired.");
    return page([output(1)]);
  });
  expect(await startProjectBuild(missing.client, start)).toMatchObject({ cursor: 1 });
  expect(writes).toBe(2);

  const conflict = uploads((name) => {
    if (name === "project_build") throw new TypeError("Disconnected");
    return page([output(1)], { ...admissionFields, baseRevision: 6 });
  });
  await expect(startProjectBuild(conflict.client, start)).rejects.toThrow("different base revision");
  expect(conflict.calls.filter(call => call.name === "project_build")).toHaveLength(1);
});

test("retains the admitted ID when the read-back fails and leaves explicit refusals alone", async () => {
  const lost = uploads((name) => {
    if (name === "project_build") return admission;
    throw new TypeError("Disconnected before read-back");
  });
  const failure: unknown = await startProjectBuild(lost.client, start).catch((error: unknown) => error);
  expect(failure instanceof ProjectBuildReadError && failure.run).toMatchObject({ ...id, cursor: 0 });
  const refused = uploads(() => { throw new Refused("Sources changed since revision 7. Current revision is 8."); });
  await expect(startProjectBuild(refused.client, start)).rejects.toThrow("Current revision is 8");
  expect(refused.calls.some(call => call.name === "project_build_read")).toBe(false);
});

test("cancellation reads the same job after a lost response and preserves an unrelated job", async () => {
  let cancelled = false;
  const terminal = result(1, "cancelled", { cause: "cancelled" });
  const peer = { ...id, buildId: "build-b" };
  const { client, calls } = mcp((name, args) => {
    if (name === "project_build_cancel") {
      expect(args.buildId).toBe(id.buildId);
      if (!cancelled) {
        cancelled = true;
        throw new TypeError("Lost cancellation response");
      }
      return { buildId: id.buildId, state: "cancelled" };
    }
    if (args.buildId === peer.buildId) return page([], { ...peer });
    return args.after === 1 ? terminalPage(terminal, []) : terminalPage(terminal);
  });
  const stopped = await cancelProjectBuild(client, resumeProjectBuild(id));
  expect(stopped.result?.status).toBe("cancelled");
  expect(calls.map(call => call.name)).toEqual(["project_build_cancel", "project_build_read"]);
  expect(await cancelProjectBuild(client, stopped)).toEqual(stopped);
  expect(await readProjectBuild(client, resumeProjectBuild(peer))).toMatchObject({ buildId: peer.buildId, state: "running", result: null });
});

test("a running cancellation is confirmed by its read-back flag before the terminal arrives", async () => {
  const { client, calls } = mcp((name) => {
    if (name === "project_build_cancel") throw new TypeError("Lost cancellation response");
    return page([output(1)], { cancelRequested: true });
  });
  expect(await cancelProjectBuild(client, resumeProjectBuild(id))).toMatchObject({ state: "running", cancelRequested: true, result: null });
  expect(calls.map(call => call.name)).toEqual(["project_build_cancel", "project_build_read"]);
  const ignored = mcp((name) => name === "project_build_cancel" ? { buildId: id.buildId, state: "running" } : page([output(1)]));
  await expect(cancelProjectBuild(ignored.client, resumeProjectBuild(id))).rejects.toThrow("Cancellation is missing on read-back");
});

test("a second lost cancellation preserves the cursor read before the retry", async () => {
  const { client, calls } = mcp(name => {
    if (name === "project_build_cancel") throw new TypeError("Lost cancellation response");
    return page([output(1)]);
  });
  const failure: unknown = await cancelProjectBuild(client, resumeProjectBuild(id)).catch((error: unknown) => error);
  expect(failure instanceof ProjectBuildReadError && failure.run).toMatchObject({ ...id, cursor: 1 });
  expect(calls.map(call => call.name)).toEqual(["project_build_cancel", "project_build_read", "project_build_cancel"]);
});

test("aborting a long read disconnects the reader without requesting cancellation", async () => {
  const controller = new AbortController();
  const { client, calls } = mcp(async (_name, args, signal) => {
    expect(args.waitMs).toBe(15000);
    expect(signal).toBe(controller.signal);
    controller.abort();
    signal?.throwIfAborted();
  });
  await expect(readProjectBuild(client, resumeProjectBuild(id), { waitMs: 15000, signal: controller.signal })).rejects.toThrow();
  expect(calls.map(call => call.name)).toEqual(["project_build_read"]);
});

test("a lookup by scoped build ID validates the operation and restores a dependency terminal", async () => {
  const dependencies = { kind: "dependencies", root: "app", package: "fixture", version: "1.2.3" };
  const terminal = result(1, "succeeded", { dependencyDiff: { files: { "package.json": "{}" } } });
  const { client, calls } = mcp((_name, args) => ({
    ...terminalPage(terminal, args.after === 1 ? [] : [terminal]), operation: dependencies, baseRevision: 7,
  }));
  const lookedUp = await lookupProjectBuild(client, { ...id, after: 1 });
  expect(lookedUp).toMatchObject({
    baseRevision: 7, run: { buildId: id.buildId, dependencyRoot: "app", result: { status: "succeeded", lastSeq: 1 } },
  });
  expect(calls.map(call => call.args.after)).toEqual([1, 0]);
  await expect(lookupProjectBuild(client, { ...id, buildId: "another-build" })).rejects.toThrow("another project or build");
  const wrongOperation = mcp(() => ({ ...page([output(1)]), operation: { kind: "deploy" }, baseRevision: 7 }));
  await expect(lookupProjectBuild(wrongOperation.client, id)).rejects.toThrow("Invalid build operation");
});

async function downloads(bytes: Uint8Array, view: object, key: "sourcesTransfer" | "transfer" | "dependencyDiffTransfer") {
  const descriptor = { transferId: "result-bytes", size: bytes.length, sha256: await checksum(bytes), chunkBytes: 8192 };
  return mcp((name, args) => {
    if (name === "project_build_read") return { ...view, [key]: descriptor };
    expect(args.transferId).toBe(descriptor.transferId);
    if (name === "transfer_cancel") return { ok: true };
    expect(name).toBe("transfer_read");
    const offset = Number(args.offset);
    const block = bytes.subarray(offset, offset + descriptor.chunkBytes);
    return { offset, nextOffset: offset + block.length, data: encodeBase64(block) };
  });
}

test("dependency admission uses the saved revision and returns only manifest and lock changes", async () => {
  const dependencies = { kind: "dependencies", root: "app/build", package: "@scope/name", version: "2.1.0" };
  const input = {
    projectId: id.projectId, baseRevision: 7, root: "app/build", package: "@scope/name",
    version: "2.1.0", requestId: "edit-deps",
  } satisfies Parameters<typeof editProjectDependencies>[1];
  const files = { "build/package.json": '{"dependencies":{"@scope/name":"2.1.0"}}', "build/package-lock.json": "{}" };
  const done = result(1, "succeeded", { dependencyDiff: { files } });
  const { client, calls } = mcp((name, args) => {
    if (name === "project_dependencies_edit") {
      expect(args).toEqual(input);
      return { ...admission, operation: dependencies };
    }
    return { ...terminalPage(done), operation: dependencies };
  });
  const run = await editProjectDependencies(client, input);
  expect(run.dependencyRoot).toBe("app/build");
  expect(await readProjectDependencyDiff(client, run)).toEqual({ files });
  expect(calls.map(call => call.name)).toEqual(["project_dependencies_edit", "project_build_read"]);

  for (const path of ["package-lock.json", "build/../package.json", "build/not-a-lock.json"]) {
    const invalid = result(1, "succeeded", { dependencyDiff: { files: { [path]: "{}" } } });
    expect(() => applyProjectBuildPage(resumeProjectBuild({ ...id, dependencyRoot: "app/build" }), terminalPage(invalid))).toThrow("unexpected file");
  }
});

test("downloads a large dependency diff and binds it to the terminal digest", async () => {
  const payload = { files: { "package-lock.json": "x".repeat(68000), "package.json": "{}" } };
  const bytes = json(payload);
  const dependencyDiffDigest = await checksum(bytes);
  const done = result(1, "succeeded", { dependencyDiffDigest });
  const run = applyProjectBuildPage(resumeProjectBuild({ ...id, dependencyRoot: "app" }), terminalPage(done));
  const resultPage = terminalPage(done, []);
  const { client, calls } = await downloads(bytes, resultPage, "dependencyDiffTransfer");
  expect(await readProjectDependencyDiff(client, run)).toEqual(payload);
  expect(calls[0]?.args).toMatchObject({ buildId: id.buildId, after: 1, dependencyDiff: true });
  expect(calls.filter(call => call.name === "transfer_read").length).toBeGreaterThan(1);
  expect(calls.at(-1)?.name).toBe("transfer_cancel");

  const changed = await downloads(json({ files: {} }), resultPage, "dependencyDiffTransfer");
  await expect(readProjectDependencyDiff(changed.client, run)).rejects.toThrow("Dependency diff digest mismatch");
});

test("reads the frozen source document through the selected build and confirms its project", async () => {
  const run = resumeProjectBuild(id);
  const sources = await downloads(json(snapshot), page([output(1)]), "sourcesTransfer");
  expect(await readProjectBuildSources(sources.client, run)).toEqual(snapshot);
  expect(sources.calls[0]?.args).toMatchObject({ buildId: id.buildId, sources: true });
  const other = await downloads(json({ ...snapshot, id: "another-project" }), page([output(1)]), "sourcesTransfer");
  await expect(readProjectBuildSources(other.client, run)).rejects.toThrow("different project");
});

test("verifies the inventory digest and every artifact against the completed run", async () => {
  const files = {
    "dist/index.html": encoder.encode("<main>Review</main>"),
    "server/manifest.json": encoder.encode('{"version":1}'),
    "server/ping.mjs": encoder.encode("export const handle = () => new Response('pong');"),
  };
  const inventory = await Promise.all(Object.entries(files).map(async ([path, data]) => ({
    path, sha256: await checksum(data), size: data.length,
  })));
  const artifactDigest = await checksum(json(inventory));
  const done = result(1, "succeeded", { buildRef: "verified-reference", artifactDigest });
  const run = applyProjectBuildPage(resumeProjectBuild(id), terminalPage(done));
  const encoded = Object.fromEntries(Object.entries(files).map(([path, data]) => [path, encodeBase64(data)]));
  const payload = { artifactDigest, inventory, files: encoded };
  const resultPage = terminalPage(done, []);
  const downloaded = await downloads(json(payload), resultPage, "transfer");
  expect(await readProjectBuildArtifacts(downloaded.client, run)).toEqual({ artifactDigest, inventory, files });
  expect(downloaded.calls[0]?.args).toMatchObject({ projectId: id.projectId, buildId: id.buildId, artifacts: true });
  for (const [invalid, error] of [
    [{ ...payload, files: { ...encoded, "dist/index.html": encodeBase64(encoder.encode("<script>bad</script>")) } }, "Artifact bytes"],
    [{ ...payload, files: { ...encoded, "dist/unlisted.html": "" } }, "unexpected artifact files"],
    [{ ...payload, inventory: inventory.slice(0, 2), files: Object.fromEntries(Object.entries(encoded).slice(0, 2)) }, "Artifact digest"],
    [{ ...payload, inventory: [{ ...inventory[0], path: "dist/../index.html" }] }, "relative path"],
    [{ ...payload, inventory: [inventory[0], ...inventory] }, "artifact path or order"],
  ] satisfies [object, string][]) {
    const attempt = await downloads(json(invalid), resultPage, "transfer");
    await expect(readProjectBuildArtifacts(attempt.client, run)).rejects.toThrow(error);
  }
  const wrongPage = await downloads(json(payload), { ...resultPage, buildId: "other-build" }, "transfer");
  await expect(readProjectBuildArtifacts(wrongPage.client, run)).rejects.toThrow("Page identity mismatch");
  expect(wrongPage.calls.map(call => call.name)).toEqual(["project_build_read", "transfer_cancel"]);
});
