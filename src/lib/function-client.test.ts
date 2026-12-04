import { expect, test } from "bun:test";
import { readFile } from "node:fs/promises";
import { parseFunctions } from "../kernel/functions";
import { renderFunctionClientRuntime } from "./function-client";

const runtime = await readFile(new URL("../mcp/runtime.js", import.meta.url), "utf8");
const manifest = parseFunctions(JSON.stringify({
  version: 1,
  functions: {
    scan: {
      entry: "functions/scan.ts", mount: "/api/scan", methods: ["POST"], actions: ["notes.save"],
      client: { input: { id: "string" }, responses: { 200: { path: "string", fileId: "string" }, 204: null } },
    },
    count: {
      entry: "functions/count.ts", mount: "/api/count", methods: ["GET"],
      client: { input: { id: "string", recursive: "boolean" }, responses: { 200: { count: "number" } } },
    },
  },
}));

function browserSdk(fetch: (path: string, init: RequestInit) => Promise<Response>) {
  const window: { miniapp?: { functions: { call(name: string, input: unknown, options?: { idempotencyKey: string }): Promise<unknown> } } } = {};
  new Function("window", "location", "fetch", renderFunctionClientRuntime(runtime, manifest))(window, { pathname: "/p/notes" }, fetch);
  if (!window.miniapp) throw Error("The runtime did not expose miniapp.");
  return window.miniapp.functions;
}

test("the browser SDK reuses the declared route and caller's POST key", async () => {
  const requests: { path: string; init: RequestInit }[] = [];
  const client = browserSdk(async (path, init) => {
    requests.push({ path, init });
    return Object.defineProperty(new Response(null, { status: 204 }), "body", { value: new Blob().stream() });
  });
  const input = { id: "receipt.pdf" };
  const options = { idempotencyKey: "scan-this-file" };
  expect(await client.call("scan", input, options)).toEqual({ status: 204 });
  expect(await client.call("scan", input, options)).toEqual({ status: 204 });
  const request = {
    path: "/p/notes/api/scan",
    init: {
      method: "POST", credentials: "same-origin", redirect: "error", body: '{"id":"receipt.pdf"}',
      headers: { accept: "application/json", "content-type": "application/json", "idempotency-key": "scan-this-file" },
    },
  };
  expect(requests).toEqual([request, request]);
  await expect(client.call("scan", { fileId: "receipt.pdf" }, options)).rejects.toMatchObject({ code: "function.client-input" });
  expect(requests).toHaveLength(2);
});

test("GET encodes its declared fields and validates the JSON response", async () => {
  const client = browserSdk(async (path, init) => {
    expect(path).toBe("/p/notes/api/count?id=a%2Fb%3Fc&recursive=false");
    expect(init).toMatchObject({ method: "GET", credentials: "same-origin", headers: { accept: "application/json" } });
    expect(init.body).toBeUndefined();
    return Response.json({ count: 1 });
  });
  expect(await client.call("count", { id: "a/b?c", recursive: false })).toEqual({ status: 200, data: { count: 1 } });
});

test("the browser rejects an undeclared status or a malformed success body", async () => {
  const client = browserSdk(async () => Response.json({ path: "notes.md", fileId: 7 }));
  await expect(client.call("scan", { id: "file" })).rejects.toMatchObject({ status: 200, code: "function.response-mismatch" });

  const undeclared = browserSdk(async () => Response.json({ path: "notes.md", fileId: "id" }, { status: 201 }));
  await expect(undeclared.call("scan", { id: "file" })).rejects.toMatchObject({ status: 201, code: "function.response-mismatch" });

  const wrongContentType = browserSdk(async () => new Response('{"path":"notes.md","fileId":"id"}'));
  await expect(wrongContentType.call("scan", { id: "file" })).rejects.toMatchObject({ status: 200, code: "function.response-mismatch" });
});

test("the browser preserves the Kernel's error status and replay code", async () => {
  const client = browserSdk(async () => Response.json({ error: "Already processed.", code: "idempotency_replay" }, { status: 409 }));
  await expect(client.call("scan", { id: "file" })).rejects.toMatchObject({ status: 409, code: "idempotency_replay", message: "Already processed." });

  const missing = browserSdk(async () => new Response(null, { status: 404 }));
  await expect(missing.call("scan", { id: "file" })).rejects.toMatchObject({ status: 404 });
});
