import { describe, expect, test } from "bun:test";
import { checksum, encodeBase64, McpClient, McpError } from "./client";

function endpoint(refusal?: unknown) {
  const calls: { name: string; arguments: Record<string, unknown> }[] = [];
  const fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
    const request = JSON.parse(String(init?.body));
    const reply = (result: unknown) => new Response(JSON.stringify({ jsonrpc: "2.0", id: request.id, result }), { headers: { "content-type": "application/json" } });
    if (request.method === "initialize") return reply({ protocolVersion: "2025-11-25" });
    if (request.method !== "tools/call") return new Response(null, { status: 202 });
    calls.push(request.params);
    if (refusal !== undefined) {
      return reply({ isError: true, content: [{ text: "Preparation refused." }], structuredContent: { error: refusal } });
    }
    const result = request.params.name === "transfer_begin" ? { transferId: "t1", size: 3, sha256: "", chunkBytes: 2 } : {};
    return reply({ structuredContent: { result } });
  }) as typeof globalThis.fetch;
  return { calls, client: new McpClient("http://kernel.test/mcp", { fetch }) };
}

test("both MCP call paths keep a refusal without a valid hint", async () => {
  const refusal = { code: "function.future-check", message: "The function could not be prepared." };
  const execution = { projectId: "app", conversationId: "chat", executorId: "device", generation: 1, callId: "call" };
  for (const error of [refusal, { ...refusal, hint: { fix: "unexpected", remedy: 123 } }]) {
    const { client } = endpoint(error);
    const responses = [
      await client.call("function_candidate_check").catch((failure: unknown) => failure),
      await client.callForAgent("function_candidate_check", {}, execution).catch((failure: unknown) => failure),
    ];
    for (const failure of responses) {
      if (!(failure instanceof McpError)) throw new Error("Expected an MCP refusal.");
      expect(failure.refusal).toEqual(refusal);
    }
  }
});

describe("McpClient.upload", () => {
  test("binds agent MCP calls to the server-fenced execution identity", async () => {
    let headers: Headers | undefined;
    const fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
      const request = JSON.parse(String(init?.body));
      headers = new Headers(init?.headers);
      if (request.method === "notifications/initialized") return new Response(null, { status: 202 });
      const result = request.method === "initialize" ? { protocolVersion: "2025-11-25" } : { structuredContent: { result: { ok: true } } };
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: request.id, result }));
    }) as typeof globalThis.fetch;
    const client = new McpClient("/mcp", { ownerId: "fixture-owner", fetch });
    await client.callForAgent("module_set", { projectId: "project-a", module: "files", on: true }, { projectId: "project-a", conversationId: "conversation-a", executorId: "device-a", generation: 8, callId: "tool-call-1", observesCallId: "original-write-1" });
    expect(headers?.get("x-konae-owner-id")).toBe("fixture-owner");
    expect(headers?.get("x-konae-execution-project")).toBe("project-a");
    expect(headers?.get("x-konae-execution-conversation")).toBe("conversation-a");
    expect(headers?.get("x-konae-execution-id")).toBe("device-a");
    expect(headers?.get("x-konae-execution-generation")).toBe("8");
    expect(headers?.get("x-konae-execution-call")).toBe("tool-call-1");
    expect(headers?.get("x-konae-execution-observes")).toBe("original-write-1");
  });

  test("names a package component in transfer_begin when asked", async () => {
    const { calls, client } = endpoint();
    await client.upload(new Uint8Array([1, 2, 3]), "app_1", "identity");
    expect(calls.map((call) => call.name)).toEqual(["transfer_begin", "transfer_write", "transfer_write", "transfer_complete"]);
    expect(calls[0].arguments).toMatchObject({ projectId: "app_1", size: 3, component: "identity" });
  });

  test("leaves component out of an ordinary upload", async () => {
    const { calls, client } = endpoint();
    await client.upload(new Uint8Array([1, 2, 3]), "app_1");
    expect(calls[0].arguments).not.toHaveProperty("component");
  });

  test("cancels a transfer when the signal aborts during transfer_begin", async () => {
    const calls: string[] = [];
    let enter!: () => void;
    let release!: () => void;
    const entered = new Promise<void>((resolve) => { enter = resolve; });
    const held = new Promise<void>((resolve) => { release = resolve; });
    const fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
      const request = JSON.parse(String(init?.body));
      if (request.method === "initialize") return new Response(JSON.stringify({ jsonrpc: "2.0", id: request.id, result: { protocolVersion: "2025-11-25" } }));
      if (request.method !== "tools/call") return new Response(null, { status: 202 });
      const name = request.params.name as string;
      calls.push(name);
      if (name === "transfer_begin") { enter(); await held; }
      const result = name === "transfer_begin" ? { transferId: "begun", size: 3, sha256: request.params.arguments.sha256, chunkBytes: 3 } : { ok: true };
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: request.id, result: { structuredContent: { result } } }));
    }) as typeof globalThis.fetch;
    const client = new McpClient("http://kernel.test/mcp", { fetch });
    const controller = new AbortController();
    const upload = client.upload(new Uint8Array([1, 2, 3]), "app_1", undefined, controller.signal);
    await entered;
    controller.abort();
    release();
    await expect(upload).rejects.toThrow();
    expect(calls).toEqual(["transfer_begin", "transfer_cancel"]);
  });

  test("cancels after a completed upload is refused and uses keepalive for cleanup", async () => {
    const calls: { name: string; keepalive?: boolean }[] = [];
    const fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
      const request = JSON.parse(String(init?.body));
      if (request.method === "initialize") return new Response(JSON.stringify({ jsonrpc: "2.0", id: request.id, result: { protocolVersion: "2025-11-25" } }));
      if (request.method !== "tools/call") return new Response(null, { status: 202 });
      const name = request.params.name as string;
      calls.push({ name, keepalive: init?.keepalive });
      const result = name === "transfer_begin"
        ? { transferId: "begun", size: 3, sha256: request.params.arguments.sha256, chunkBytes: 3 }
        : { ok: true };
      const toolResult = name === "transfer_complete"
        ? { isError: true, content: [{ text: "Completion refused" }], structuredContent: { result: null } }
        : { structuredContent: { result } };
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: request.id, result: toolResult }));
    }) as typeof globalThis.fetch;
    const client = new McpClient("http://kernel.test/mcp", { fetch });
    await expect(client.upload(new Uint8Array([1, 2, 3]), "app_1")).rejects.toThrow("Completion refused");
    expect(calls.map(({ name }) => name)).toEqual(["transfer_begin", "transfer_write", "transfer_complete", "transfer_cancel"]);
    expect(calls.at(-1)?.keepalive).toBe(true);
  });

  test("cancels a download whose response has an invalid size", async () => {
    const { calls, client } = endpoint();
    await expect(client.download({ transferId: "bad", size: 32 * 1024 * 1024 + 1, sha256: "", chunkBytes: 1 })).rejects.toThrow("Invalid MCP download size");
    expect(calls.map((call) => call.name)).toEqual(["transfer_cancel"]);
  });
});

test.each([false, true])("parallel download bounds reads and cancels after validation (invalid block: %s)", async (invalidBlock) => {
  const contents = Uint8Array.from([1, 2, 3, 4, 5, 6, 7, 8, 9]);
  const waiting = [Promise.withResolvers<void>(), Promise.withResolvers<void>(), Promise.withResolvers<void>()];
  const batchStarted = Promise.withResolvers<void>();
  const reads: number[] = [];
  let cancels = 0;
  const fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
    const request = JSON.parse(String(init?.body));
    const reply = (result: unknown) => Response.json({ jsonrpc: "2.0", id: request.id, result });
    if (request.method === "initialize") return reply({ protocolVersion: "2025-11-25" });
    if (request.method !== "tools/call") return new Response(null, { status: 202 });
    if (request.params.name === "transfer_cancel") {
      cancels++;
      return reply({ structuredContent: { result: {} } });
    }
    const offset = Number(request.params.arguments.offset);
    reads.push(offset);
    if (reads.length === waiting.length) batchStarted.resolve();
    await waiting[offset / 2]?.promise;
    const data = contents.subarray(offset, offset + 2);
    const nextOffset = offset === 2 && invalidBlock ? offset + 1 : offset + data.length;
    return reply({ structuredContent: { result: { data: encodeBase64(data), offset, nextOffset } } });
  }) as typeof globalThis.fetch;
  const client = new McpClient("/mcp", { fetch });
  const result = client.download({ transferId: "source", size: contents.length, sha256: await checksum(contents), chunkBytes: 2 }, undefined, { parallel: true });
  await batchStarted.promise;
  expect(reads).toEqual([0, 2, 4]);
  waiting[2].resolve();
  waiting[1].resolve();
  expect(cancels).toBe(0);
  waiting[0].resolve();
  if (invalidBlock) {
    await expect(result).rejects.toThrow("Invalid MCP download block.");
    expect(reads).toEqual([0, 2, 4]);
  } else {
    expect(await result).toEqual(contents);
    expect(reads).toEqual([0, 2, 4, 6, 8]);
  }
  expect(cancels).toBe(1);
});

describe("McpClient.cancelSourceRead", () => {
  test("names the pending source request and keeps the cancellation alive", async () => {
    const calls: { name: string; arguments: Record<string, unknown>; keepalive?: boolean }[] = [];
    const fetch = (async (_input: RequestInfo | URL, init?: RequestInit) => {
      const request = JSON.parse(String(init?.body));
      if (request.method === "initialize") return new Response(JSON.stringify({ jsonrpc: "2.0", id: request.id, result: { protocolVersion: "2025-11-25" } }));
      if (request.method !== "tools/call") return new Response(null, { status: 202 });
      calls.push({ ...request.params, keepalive: init?.keepalive });
      return new Response(JSON.stringify({ jsonrpc: "2.0", id: request.id, result: { structuredContent: { result: { cancelled: true } } } }));
    }) as typeof globalThis.fetch;
    const client = new McpClient("http://kernel.test/mcp", { fetch });
    await client.cancelSourceRead("app_1", "request-1");
    expect(calls).toEqual([{ name: "project_sources_read", arguments: { projectId: "app_1", cancelRequestId: "request-1" }, keepalive: true }]);
  });
});
