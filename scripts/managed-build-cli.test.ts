import { afterEach, beforeEach, expect, spyOn, test } from "bun:test";
import { mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { McpClient } from "../src/mcp/client";
import { buildRemote } from "./managed-build-cli";
import { BuildConsole } from "./guest-console";

const projectId = "cancel_fixture";
const buildId = "build-fixture";
let root: string;

beforeEach(async () => {
  root = await mkdtemp(path.join(tmpdir(), "konae-remote-cancel-"));
  await mkdir(path.join(root, "app"));
  await writeFile(path.join(root, "app/index.html"), "<main>Cancellation fixture</main>");
  await writeFile(path.join(root, "konae.json"), JSON.stringify({
    id: projectId, name: "Cancellation fixture", slug: "cancellation", visibility: "public", manifest: { version: 1 },
  }));
});

afterEach(() => rm(root, { force: true, recursive: true }));

type Scenario = "cut before headers" | "cut during body" | "lost cancel reply" | "lost cancel request"
  | "unavailable" | "invalid reply ID" | "invalid reply result" | "unverified success"
  | "interrupt upload" | "interrupt admission" | "interrupt lost admission";

function installation(scenario: Scenario) {
  let identity = { projectId, buildId, inputDigest: "a".repeat(64), candidateDigest: "" };
  let transfer = { transferId: "snapshot", sha256: "", size: 0, chunkBytes: 8192 };
  let cancels = 0;
  let cancelled = false;
  let lostRead = false;
  const calls: object[] = [];
  const tools: string[] = [];
  const cut = scenario === "cut before headers" || scenario === "cut during body" ? Bun.listen({
    hostname: "127.0.0.1",
    port: 0,
    socket: {
      data(socket) {
        if (scenario === "cut during body") {
          socket.write('HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000\r\nConnection: close\r\n\r\n{"jsonrpc":');
        }
        socket.end();
      },
    },
  }) : undefined;
  const client = new McpClient("http://fixture.test/mcp", {
    async fetch(_url, init) {
      const request = JSON.parse(String(init?.body));
      const reply = (result: unknown) => Response.json({ jsonrpc: "2.0", id: request.id, result });
      if (request.method === "initialize") return reply({ protocolVersion: "2025-11-25" });
      if (request.method === "notifications/initialized") return new Response(null, { status: 202 });
      const { name, arguments: args } = request.params;
      tools.push(name);
      const respond = (result: unknown) => reply({ content: [], structuredContent: { result } });
      switch (name) {
        case "session_inspect":
          return respond({ ownerId: "owner", projectIds: [projectId], managedBuilds: true, buildWorkerAvailable: true,
            can: { read: true, projectBuild: true, projectBuildRead: true } });
        case "project_inspect":
          return respond({ project: { id: projectId }, deployment: null, sourcesRevision: 0 });
        case "transfer_begin":
          transfer = { ...transfer, size: args.size, sha256: args.sha256 };
          return respond(transfer);
        case "transfer_status":
          return respond({ ...transfer, complete: true });
        case "transfer_write":
          if (scenario === "interrupt upload") {
            process.emit("SIGINT", "SIGINT");
            init?.signal?.throwIfAborted();
          }
          return respond({ ok: true });
        case "transfer_complete":
        case "transfer_cancel":
          return respond({ ok: true });
        case "project_build":
          identity = { ...identity, candidateDigest: args.candidateDigest };
          if (scenario === "interrupt admission" || scenario === "interrupt lost admission") {
            process.emit("SIGINT", "SIGINT");
            init?.signal?.throwIfAborted();
            if (scenario === "interrupt lost admission") throw new TypeError("Connection closed after admission");
          }
          return respond({ ...identity, cursor: 0, state: "queued", baseRevision: 0, operation: { kind: "build", mode: "production" } });
        case "project_build_cancel":
          calls.push({ name, ...args });
          cancels++;
          if (cancels === 1 && scenario === "lost cancel request") throw new TypeError("Connection closed before the cancel reached the server");
          if (scenario === "unverified success") return respond({ buildId, state: "succeeded" });
          cancelled = true;
          if (cancels === 1 && scenario === "lost cancel reply") throw new TypeError("Cancellation reply lost");
          return respond({ buildId, state: "cancelled" });
        case "project_build_read": {
          calls.push({ name, ...args });
          const page = { ...identity, firstSeq: 1, truncated: false, baseRevision: 0, operation: { kind: "build", mode: "production" } };
          const event = { v: 1, buildId, candidateDigest: identity.candidateDigest };
          if (args.after === 0) {
            return respond({ ...page, events: [{ ...event, seq: 1, kind: "phase", phase: "queued" }], nextCursor: 1, state: "queued" });
          }
          if (args.waitMs === 15_000 && cancels === 0) {
            process.emit("SIGINT", "SIGINT");
            init?.signal?.throwIfAborted();
          }
          if (scenario === "unavailable" || args.artifacts === true) return new Response(null, { status: 503 });
          if (scenario === "invalid reply ID") return Response.json({ jsonrpc: "2.0", id: "different-request" });
          if (scenario === "invalid reply result") return reply(null);
          if (scenario === "unverified success") {
            const result = { ...event, seq: 2, kind: "result", status: "succeeded", cause: "completed", lastSeq: 2,
              inputDigest: identity.inputDigest, buildRef: "build-ref", artifactDigest: "b".repeat(64) };
            return respond({ ...page, events: [result], nextCursor: 2, state: "succeeded", result });
          }
          if (!lostRead) {
            lostRead = true;
            if (cut) return fetch(`http://127.0.0.1:${cut.port}`, init);
            return new Response(new ReadableStream({
              start(controller) { controller.error(new TypeError("First cancellation read-back lost")); },
            }));
          }
          if (!cancelled) return respond({ ...page, events: [], nextCursor: 1, state: "queued" });
          const result = { ...event, seq: 2, kind: "result", status: "cancelled", cause: "cancelled", lastSeq: 2, inputDigest: identity.inputDigest };
          return respond({ ...page, events: [result], nextCursor: 2, state: "cancelled", cancelRequested: true, result });
        }
        default: throw Error(`Unexpected ${name}`);
      }
    },
  });
  return { client, calls, tools, close: () => cut?.stop(true) };
}

const scenarios: Scenario[] = ["cut before headers", "cut during body", "lost cancel reply", "lost cancel request",
  "unavailable", "invalid reply ID", "invalid reply result", "unverified success"];
test.each(scenarios)("remote cancellation handles %s", async scenario => {
  const { client, calls, close } = installation(scenario);
  const lines: string[] = [];
  const stdout = spyOn(process.stdout, "write").mockImplementation(chunk => { lines.push(String(chunk)); return true; });
  const stderr = spyOn(console, "error").mockImplementation(() => {});
  const exitCode = process.exitCode;
  try {
    await buildRemote({ root, installation: "http://fixture.test", client, jsonl: true });
    expect(process.exitCode).toBe(130);
    const read = (after: number, waitMs = 0) => ({ name: "project_build_read", projectId, buildId, after, waitMs });
    const cancel = { name: "project_build_cancel", projectId, buildId };
    const events = lines.map(line => JSON.parse(line));
    const protocolError = scenario === "invalid reply ID" ? "Invalid MCP response ID."
      : scenario === "invalid reply result" ? "Invalid MCP response result." : undefined;
    const expected: object[] = [read(0), read(1, 15_000), cancel, read(1)];
    if (scenario === "unverified success") {
      expected.push({ ...read(2), artifacts: true });
    } else if (!protocolError) {
      expected.push(read(1));
    }
    if (scenario === "lost cancel request") expected.push(cancel, read(1));
    if (scenario === "unavailable") expected.push(read(1), read(1));
    if (scenario === "unavailable" || protocolError || scenario === "unverified success") {
      const cursor = scenario === "unverified success" ? 2 : 1;
      expect(events).toMatchObject([{ kind: "phase", phase: "queued", seq: 1, buildId }]);
      expect(stderr).toHaveBeenCalledWith(expect.stringContaining(`Could not verify build ${buildId} for ${projectId} at cursor ${cursor}`));
      if (protocolError) expect(stderr).toHaveBeenCalledWith(expect.stringContaining(protocolError));
    } else {
      expect(events).toMatchObject([
        { kind: "phase", phase: "queued", seq: 1, buildId },
        { kind: "result", status: "cancelled", seq: 2, buildId },
      ]);
      expect(stderr).not.toHaveBeenCalled();
    }
    expect(calls).toEqual(expected);
  } finally {
    close();
    stdout.mockRestore();
    stderr.mockRestore();
    process.exitCode = exitCode ?? 0;
  }
});

test.each(["interrupt upload", "interrupt admission", "interrupt lost admission"] as const)("remote cancellation during %s", async scenario => {
  const { client, tools } = installation(scenario);
  const lines: string[] = [];
  const stdout = spyOn(process.stdout, "write").mockImplementation(chunk => { lines.push(String(chunk)); return true; });
  const exitCode = process.exitCode;
  try {
    await buildRemote({ root, installation: "http://fixture.test", client, jsonl: true });
    expect(process.exitCode).toBe(130);
    expect(tools.filter(tool => tool === "transfer_cancel")).toHaveLength(1);
    const results = lines.map(line => JSON.parse(line)).filter(event => event.kind === "result");
    expect(results).toMatchObject([{ status: "cancelled" }]);
    if (scenario === "interrupt upload") {
      expect(tools).not.toContain("transfer_complete");
      expect(tools).not.toContain("project_build");
      expect(tools).not.toContain("project_build_cancel");
    } else {
      expect(tools.filter(tool => tool === "project_build")).toHaveLength(1);
      expect(tools.filter(tool => tool === "project_build_cancel")).toHaveLength(1);
      expect(results).toMatchObject([{ buildId, seq: 2 }]);
    }
  } finally {
    stdout.mockRestore();
    process.exitCode = exitCode ?? 0;
  }
});

test("terminal output filters control bytes while JSONL retains the original text", () => {
  const printed: string[] = [];
  const stdout = spyOn(process.stdout, "write").mockImplementation(chunk => { printed.push(String(chunk)); return true; });
  try {
    const fragments = ["build\u0000", "\rstep\u0008\n"];
    const terminal = new BuildConsole(false);
    for (const fragment of fragments) terminal.output("stdout", fragment);
    expect(printed.join("")).toBe("buildstep\n");
    printed.length = 0;
    const jsonl = new BuildConsole(true);
    for (const fragment of fragments) jsonl.output("stdout", fragment);
    expect(printed.map(line => JSON.parse(line).text)).toEqual(fragments);
  } finally {
    stdout.mockRestore();
  }
});
