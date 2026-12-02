import { describe, expect, test } from "bun:test";
import { createPreviewDocument } from "./preview";
import { cloneStarter } from "../lib/starter";
import type { PreviewMcpRequest } from "../mcp/preview";

const hook = await Bun.file(new URL("./useRuntimeBridge.ts", import.meta.url)).text();
const bridge = await Bun.file(new URL("./frame-bridge.ts", import.meta.url)).text();

function previewFrame(sdk = true) {
  const project = cloneStarter();
  if (!sdk) {
    project.manifest.visibility = "public";
    project.modules = { actions: { on: false }, auth: { on: false }, files: { on: false } };
    project.files = { "index.html": "<main>Static</main>" };
  }
  const html = createPreviewDocument(project);
  const bootstrap = html.match(/<script data-konae-(?:runtime|preview-reporter)>([\s\S]*?)<\/script>/)?.[1];
  if (!bootstrap) throw new Error("Preview bootstrap script is missing.");
  const greetings: unknown[] = [];
  const parent = { postMessage: (message: unknown) => greetings.push(message) };
  const window: { miniapp?: { auth: { session(): Promise<unknown> } } } = {};
  const listeners = new Map<string, (event: unknown) => void>();
  const addEventListener = (name: string, handler: (event: unknown) => void) => listeners.set(name, handler);
  const errors: Array<{ textContent?: string }> = [];
  const document = {
    createElement: () => ({ dataset: {}, style: {} }),
    body: { appendChild: (element: { textContent?: string }) => errors.push(element) },
  };
  new Function("window", "parent", "document", "addEventListener", bootstrap)(window, parent, document, addEventListener);
  const connect = (capability: string) => {
    const sent: PreviewMcpRequest[] = [];
    const port: {
      postMessage(message: PreviewMcpRequest): void;
      start(): void;
      onmessage?: (event: { data: unknown }) => void;
    } = { postMessage: (message) => { sent.push(message); }, start() {} };
    listeners.get("message")!({ source: parent, ports: [port], data: { channel: "konae-runtime", type: "connect", capability } });
    function respond(method: string, outcome: { result: unknown } | { error: { message: string } }) {
      const request = sent.find((packet) => packet.method === method);
      expect(request?.id).toBeDefined();
      port.onmessage?.({ data: { jsonrpc: "2.0", id: request!.id, ...outcome } });
    }
    return {
      sent,
      methods: () => sent.map((packet) => packet.method),
      reply(method: string, result: unknown) { respond(method, { result }); },
      refuse(method: string, message: string) { respond(method, { error: { message } }); },
    };
  };
  return { window, greetings, connect, errors, listeners };
}

describe("runtime handshake", () => {
  test("the host takes the iframe element, not a ref object", () => {
    expect(hook).toContain("iframe: HTMLIFrameElement | null");
    expect(bridge).not.toContain("iframeRef: RefObject");
    expect(hook).toContain("}, [host, iframe]);");
  });

  test("the host offers three ways to complete the handshake", () => {
    expect(bridge).toContain('iframe.addEventListener("load", connect)');
    expect(bridge).toContain('window.addEventListener("message", greeting)');
    expect(bridge).toMatch(/\n\s*connect\(\);\n/);
  });

  test("failures are cleared per document, not per connect", () => {
    expect(bridge).toContain("documentStarted(iframe.srcdoc);");
    expect(bridge).not.toContain("clearPreviewErrors()");
  });

  test("a late handshake confirms its own port without replacing a newer ready port", async () => {
    const frame = previewFrame();
    expect(frame.greetings).toEqual([{ channel: "konae-runtime", type: "hello" }]);
    const old = frame.connect("old");
    const next = frame.connect("next");
    expect(old.sent[0].params?._meta).toEqual({ "konae/capability": "old" });
    next.reply("initialize", {});
    await Bun.sleep(0);
    old.reply("initialize", {});
    await Bun.sleep(0);
    expect(old.methods()).toEqual(["initialize", "notifications/initialized"]);
    expect(old.sent[1].params?._meta).toEqual({ "konae/capability": "old" });
    const pending = frame.window.miniapp!.auth.session();
    await Bun.sleep(0);
    expect(next.methods()).toEqual(["initialize", "notifications/initialized", "tools/call"]);
    expect(next.sent.every((packet) => packet.params?._meta?.["konae/capability"] === "next")).toBe(true);
    next.reply("tools/call", { structuredContent: { result: "next" } });
    expect(await pending).toBe("next");
  });

  test("a replaced port still answers work that was sent before replacement", async () => {
    const frame = previewFrame();
    const old = frame.connect("old");
    old.reply("initialize", {});
    const first = frame.window.miniapp!.auth.session();
    await Bun.sleep(0);
    expect(old.methods()).toEqual(["initialize", "notifications/initialized", "tools/call"]);
    const next = frame.connect("next");
    expect(next.methods()).toEqual(["initialize"]);
    next.reply("initialize", {});
    await Bun.sleep(0);
    const second = frame.window.miniapp!.auth.session();
    old.reply("tools/call", { structuredContent: { result: "old" } });
    expect(await first).toBe("old");
    await Bun.sleep(0);
    next.reply("tools/call", { structuredContent: { result: "next" } });
    expect(await second).toBe("next");
  });

  test("a failed replacement keeps the last confirmed connection available", async () => {
    const frame = previewFrame();
    const old = frame.connect("old");
    old.reply("initialize", {});
    await Bun.sleep(0);
    const next = frame.connect("next");
    next.refuse("initialize", "Initialization failed");
    const request = frame.window.miniapp!.auth.session();
    await Bun.sleep(0);
    expect(next.methods()).toEqual(["initialize"]);
    expect(old.methods()).toEqual(["initialize", "notifications/initialized", "tools/call"]);
    old.reply("tools/call", { structuredContent: { result: "old" } });
    expect(await request).toBe("old");
  });

  test("the reporter sends an early error after connecting without installing the SDK", async () => {
    const frame = previewFrame(false);
    expect(frame.window.miniapp).toBeUndefined();
    frame.listeners.get("error")!({ message: "Capsule startup failed", error: { stack: "at app.js" } });
    expect(frame.errors[0]?.textContent).toBe("Capsule startup failed\n\nat app.js");
    const connection = frame.connect("reporter");
    expect(connection.sent[0].params?._meta).toEqual({ "konae/capability": "reporter" });
    connection.reply("initialize", {});
    await Bun.sleep(0);
    expect(connection.sent[2]?.params).toMatchObject({ name: "preview_error", arguments: { kind: "error", message: "Capsule startup failed", stack: "at app.js" } });
    connection.reply("tools/call", { structuredContent: { result: null } });
  });
});
