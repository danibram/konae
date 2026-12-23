import { describe, expect, test } from "bun:test";
import { readdirSync, readFileSync } from "node:fs";
import path from "node:path";
import { sdkPromptSection } from "../agent/sdk-section.generated";
import { buildSystemPrompt } from "../agent/system-prompt";
import { cloneStarter } from "../lib/starter";
import { checkModuleChange } from "../lib/module-state";
import { runtimeClient } from "../runtime/preview";
import { internalKernelModules, sdkContract, type SdkContract, type SdkError } from "./contract";
import { functionAwaitSection, renderFunctionAwaitSection, renderAll, renderedPaths, renderPromptSection, renderSdkReferences } from "./render";

const root = path.resolve(import.meta.dir, "../..");
const read = (file: string) => readFileSync(path.join(root, file), "utf8");
const publishedSdk = read("src/mcp/runtime.js");

function exposedCalls(source: string): string[] {
  const window: { miniapp?: Record<string, Record<string, unknown>> } = {};
  new Function("window", "location", "addEventListener", "parent", "document", source)(window, { pathname: "/" }, () => {}, undefined, undefined);
  return Object.entries(window.miniapp ?? {}).flatMap(([module, calls]) =>
    Object.entries(calls).filter(([call, value]) => typeof value === "function" || module === "page" && call === "params" && Boolean(value && typeof value === "object")).map(([call]) => `${module}.${call}`));
}

function contractCallNames(contract: SdkContract = sdkContract) {
  return contract.modules.flatMap((module) => module.calls.map((call) => `${module.name}.${call.name}`));
}

function drift(named: string[], contract: SdkContract = sdkContract) {
  const listed = contractCallNames(contract);
  return {
    notInContract: [...new Set(named)].filter((call) => !listed.includes(call)).sort(),
    missing: listed.filter((call) => !named.includes(call)).sort() };
}

function namedCalls(text: string): string[] {
  return [...text.matchAll(/\bminiapp\.([a-z]+)\.([a-zA-Z]+)\b/g)].map((match) => `${match[1]}.${match[2]}`);
}

const agreed = { notInContract: [], missing: [] };

function withExtraCall(): SdkContract {
  const contract = structuredClone(sdkContract) as unknown as SdkContract;
  contract.modules[0].calls.push({ ...contract.modules[0].calls[0], name: "refresh", signature: "miniapp.auth.refresh()", examples: [{ code: "await miniapp.auth.refresh();" }] });
  return contract;
}

describe("the SDK contract", () => {
  test("describes module settings and renders the Kernel reader", () => {
    const seo = sdkContract.modules.find((module) => module.name === "seo");
    expect(seo).toMatchObject({
      permission: "publish",
      switch: true,
      agentRule: "after-owner-confirms",
      requires: [],
      options: [
        { key: "canonical", type: "enum", values: ["domain", "hostname", "path"], default: null },
        { key: "image", type: "path", default: null }] });
    expect(seo?.uses).toBeDefined();
    expect(sdkContract.modules.map((module) => module.title)).toEqual(["App accounts", "Data and actions", "Page address values", "File storage", "Outgoing calls", "Incoming routes", "Search listing", "Server functions", "App MCP", "Documents", "OCR", "Search app data", "File intake"]);
    expect(seo?.options[0].valueLabels).toEqual({ domain: "Custom domain", hostname: "Generated hostname", path: "Path address" });
    expect(sdkContract.modules.filter((module) => module.switch).map((module) => module.name)).toEqual(["auth", "actions", "files", "calls", "http", "seo", "functions", "mcp", "documents", "ocr", "search", "file-intake"]);
    const files = sdkContract.modules.find((module) => module.name === "files");
    expect(files).toMatchObject({ title: "File storage", switch: true, requires: ["auth"], options: [{ key: "fileAccess", label: "Who can open uploaded files", valueLabels: { "app-users": "All signed-in users" }, defaultLabel: "What the app sets for each file" }] });
    expect(Object.keys(renderAll())).toContain("kernel-rs/kernel/src/modules.json");
    const modules = JSON.parse(renderAll()["kernel-rs/kernel/src/modules.json"]);
    expect(modules.modules.actions.switch).toBe(true);
    expect(modules.modules.files.switch).toBe(true);
    expect(modules.modules.seo.switch).toBe(true);
    expect(modules.modules.seo.options).toEqual(seo?.options);
  });

  test("renders the Functions guide await guarantees from the shared operation contract", () => {
    expect(read("docs/functions.md").match(functionAwaitSection)?.[0]).toBe(renderFunctionAwaitSection());
  });

  test("renders owner-facing module titles and enum labels in the generated docs", () => {
    const docs = renderAll()["docs/sdk.md"];
    expect(docs).toContain("## Search listing (`seo`)");
    expect(docs).toContain("`path` (Path address)");
  });

  test("the shared module cases keep editor answers aligned with the Kernel", () => {
    const cases = JSON.parse(read("kernel-rs/kernel/src/module-cases.json")) as Array<Record<string, any>>;
    for (const item of cases) {
      expect(checkModuleChange(item), item.case).toEqual(item.error === null ? null : { code: item.code, message: item.error });
    }
  });

  test("lists each module and call once, with a signature and an example that name it", () => {
    const calls = contractCallNames();
    expect(new Set(calls).size).toBe(calls.length);
    expect(calls).toEqual(["auth.session", "auth.options", "auth.signIn", "auth.signInWithPassword", "auth.signInWithPasskey", "auth.managePasskeys", "auth.signInWithGoogle", "auth.signUp", "auth.signUpWithPasskey", "auth.requestPasswordReset", "auth.readLink", "auth.completeLink", "auth.continueToApp", "auth.signOut", "actions.call", "page.params", "page.url", "files.list", "files.upload", "files.url", "files.update", "files.delete", "functions.call"]);
    for (const module of sdkContract.modules) {
      for (const call of module.calls) {
        const name = `miniapp.${module.name}.${call.name}`;
        expect(call.signature === name || call.signature.startsWith(`${name}(`)).toBe(true);
        expect(call.examples.some((example) => example.code.includes(name) && (call.signature === name || example.code.includes(`${call.name}(`)))).toBe(true);
      }
    }
  });

  test("names authentication-required on every call a signed-out visitor cannot make", () => {
    for (const module of sdkContract.modules) {
      for (const call of module.calls.filter((call) => !call.signedOut)) {
        const refusal = call.name === "continueToApp" ? "Sign in before continuing to the app." : "authentication-required";
        expect(call.errors.map((error) => error.message)).toContain(refusal);
      }
    }
  });
});

describe("runtime.js and the preview client expose exactly the contract", () => {
  test("the published SDK puts every contract call on window.miniapp and nothing else", () => {
    expect(drift(exposedCalls(publishedSdk))).toEqual(agreed);
  });

  test("the editor preview client exposes the same calls", () => {
    expect(drift(exposedCalls(runtimeClient))).toEqual(agreed);
  });

  test("page.url keeps the path address prefix on both SDK doors", () => {
    const paths = ["/", "/p/spring-menu/posts/hello"];
    for (const source of [publishedSdk, runtimeClient]) {
      for (const pathname of paths) {
        const window: Record<string, any> = {};
        new Function("window", "location", "addEventListener", "parent", "document", source)(window, { pathname }, () => {}, { postMessage: () => {} }, { querySelector: () => undefined });
        const expected = source === runtimeClient || !pathname.startsWith("/p/") ? "/posts/next" : "/p/spring-menu/posts/next";
        expect(window.miniapp.page.url("/posts/next")).toBe(expected);
      }
    }
  });

  test("the published SDK calls exactly the runtime tools the contract lists", () => {
    const used = [...new Set([...publishedSdk.matchAll(/\bcall\('([a-z_]+)'/g)].map((match) => match[1]))].sort();
    const listed = [...new Set(sdkContract.modules.flatMap((module) => module.calls.flatMap((call) => call.tools)))].sort();
    expect(used).toEqual(listed);
  });

  test("a call the contract does not list, or one it lists that the SDK lacks, is reported", () => {
    expect(drift([...exposedCalls(publishedSdk), "files.remove"]).notInContract).toEqual(["files.remove"]);
    expect(drift(exposedCalls(publishedSdk), withExtraCall()).missing).toEqual(["auth.refresh"]);
  });
});

describe("every documented message is one the code returns", () => {
  const kernel = ["kernel-rs/kernel/src", "kernel-rs/konae/src"]
    .flatMap((dir) => readdirSync(path.join(root, dir), { recursive: true }).filter((file) => file.endsWith(".rs")).map((file) => read(`${dir}/${file}`)))
    .join("\n");
  const preview = ["src/runtime/host.ts", "src/runtime/security.ts", "src/kernel/actions.ts", "src/mcp/preview.ts"].map(read).join("\n");

  function inSource(message: string, source: string) {
    const pattern = message
      .split(/(<key>|<names>|<name>|<field>|<kind>|<limit>|\d+)/)
      .map((part) => {
        if (part === "<limit>") return String.raw`(?:\{\w*\}|\$\{[^}]+\})`;
        if (part === "<key>" || part === "<name>" || part === "<names>" || part === "<field>" || part === "<kind>") return String.raw`(?:\{\w+\}|\$\{[^}]+\}|${part})`;
        if (/^\d+$/.test(part)) return String.raw`(?:${part}|\$\{[^}]+\})`;
        return part.replace(/[.*+?^${}()|[\]\\]/g, "\\$&").replace(/\\([{}])/g, "\\$1\\$1?");
      }).join("");
    return new RegExp(pattern).test(source);
  }

  const errors = [
    ...sdkContract.errors,
    ...sdkContract.modules.flatMap((module) => module.calls.flatMap((call) => call.errors)),
    ...sdkContract.modules.flatMap((module) => module.declarations.flatMap((declaration): readonly SdkError[] => ("errors" in declaration ? declaration.errors : []))),
  ];

  test.each(errors.map((error) => [error.message, error] as const))("%s", (_, error) => {
    expect(inSource(error.message, error.source === "kernel" ? kernel : publishedSdk)).toBe(true);
    for (const message of error.preview ?? []) expect(inSource(message, preview)).toBe(true);
  });

  test("a message the code does not return is caught", () => {
    expect(inSource("Server action not declared.", kernel)).toBe(true);
    expect(inSource("Server action is missing.", kernel)).toBe(false);
    expect(inSource("Files must be between 1 byte and <limit>.", kernel)).toBe(true);
    expect(inSource("Files must be between 2 bytes and <limit>.", kernel)).toBe(false);
  });
});

describe("the rendered readers", () => {
  test("all four checked-in files match the current rendering", () => {
    const rendered = renderAll();
    expect(Object.keys(rendered).sort()).toEqual([
      "docs/sdk.md", "kernel-rs/kernel/src/modules.json", "kernel-rs/konae/src/sdk-guide.json", "src/agent/sdk-section.generated.ts"]);
    for (const [file, contents] of Object.entries(rendered)) {
      expect({ file, contents: read(file) }).toEqual({ file, contents });
    }
  });

  test("module names are unique across the SDK and internal Kernel modules", () => {
    const names = sdkContract.modules.map((module) => module.name);
    const allNames = [...names, ...Object.keys(internalKernelModules)];
    expect(new Set(allNames).size).toBe(allNames.length);
    const rendered = renderAll();
    const manifest = JSON.parse(rendered[renderedPaths.modules]);
    const guide = JSON.parse(rendered[renderedPaths.guide]);
    const referencePaths = names.map((name) => `/reference/sdk/${name}.md`);
    expect(Object.keys(manifest.modules)).toEqual(allNames);
    expect(guide.modules.map((module: { name: string }) => module.name)).toEqual(names);
    expect(Object.keys(renderSdkReferences())).toEqual(referencePaths);
    expect([...renderPromptSection().matchAll(/^(\/reference\/sdk\/\S+\.md): /gm)].map(([, file]) => file)).toEqual(referencePaths);
  });

  test("preview notes and example comments stay in the module reference and docs", () => {
    const callNote = "A preview-specific call note.";
    const errorNote = "A preview-specific refusal.";
    const exampleNote = "An annotated example.";
    const withPreview = (error: SdkError) => ({ ...error, preview: [errorNote] });
    const changed: SdkContract = {
      ...sdkContract,
      errors: sdkContract.errors.map(withPreview),
      modules: sdkContract.modules.map((module) => ({
        ...module,
        declarations: module.declarations.map((declaration) => "errors" in declaration
          ? { ...declaration, errors: declaration.errors.map(withPreview) }
          : declaration),
        calls: module.calls.map((call) => ({
          ...call,
          preview: callNote,
          errors: call.errors.map(withPreview), examples: call.examples.map((example) => ({...example, comment: exampleNote })) })) })) };
    const before = renderAll();
    const after = renderAll(changed);
    expect(after[renderedPaths.guide]).toBe(before[renderedPaths.guide]);
    expect(after[renderedPaths.modules]).toBe(before[renderedPaths.modules]);
    expect(renderPromptSection(changed)).toBe(renderPromptSection());
    const authReference = renderSdkReferences(changed)["/reference/sdk/auth.md"];
    expect(authReference).toContain(callNote);
    expect(authReference).toContain(exampleNote);
    expect(after[renderedPaths.docs]).toContain(callNote);
    expect(after[renderedPaths.docs]).toContain(errorNote);
    expect(after[renderedPaths.docs]).toContain(exampleNote);
  });

  test("the sign-in page example is in every reference and stays out of the base prompt", () => {
    const example = sdkContract.modules.find((module) => module.name === "auth")!.declarations[0].example;
    expect(example.map((part) => part.file)).toEqual(["pages/auth/sign-in.html", "app.js"]);
    const guide = JSON.parse(renderAll()[renderedPaths.guide]);
    expect(guide.modules[0].declarations[0].example).toEqual(example);
    for (const { code } of example) {
      expect(renderSdkReferences()["/reference/sdk/auth.md"]).toContain(code);
      expect(renderAll()[renderedPaths.docs]).toContain(code);
      expect(buildSystemPrompt(cloneStarter())).not.toContain(code);
    }
  });

  test("editing the contract changes every reader", () => {
    const before = renderAll();
    const after = renderAll(withExtraCall());
    for (const file of Object.values(renderedPaths).filter((file) => file !== renderedPaths.modules)) {
      expect(after[file]).not.toBe(before[file]);
      expect(after[file]).toContain("miniapp.auth.refresh()");
    }
    expect(after[renderedPaths.modules]).toBe(before[renderedPaths.modules]);
    const changedMetadata = structuredClone(sdkContract) as unknown as SdkContract;
    changedMetadata.modules.find((module) => module.name === "seo")!.permission = "manage_users";
    expect(renderAll(changedMetadata)[renderedPaths.modules]).not.toBe(before[renderedPaths.modules]);
  });

  test("the build agent's prompt carries the rendered section and names no other call", () => {
    const prompt = buildSystemPrompt(cloneStarter());
    expect(sdkPromptSection).toBe(renderPromptSection());
    expect(prompt).toContain(sdkPromptSection);
    const unnamed = sdkContract.modules.flatMap((module) => module.calls.filter((call) => call.referenceOnly).map((call) => `${module.name}.${call.name}`));
    expect(drift(namedCalls(prompt))).toEqual({ notInContract: [], missing: unnamed.sort() });
    expect(namedCalls(renderSdkReferences()["/reference/sdk/auth.md"])).toEqual(expect.arrayContaining(unnamed));
  });

  test("the prompt, guide and docs carry every module and the agent read-back rule", () => {
    const prompt = buildSystemPrompt(cloneStarter());
    for (const module of sdkContract.modules) {
      expect(prompt).toContain(`/reference/sdk/${module.name}.md: ${module.summary}`);
      const controls = prompt.split("\n").find((line) => line.startsWith(`- ${module.name}.`));
      expect(controls).toContain(`Permission: ${module.permission}. Build agent rule: ${module.agentRule}.`);
      expect(read("docs/sdk.md")).toContain(`## ${module.title} (\`${module.name}\`)`);
    }
    expect(prompt).toContain("module_set changes switchable modules or their options; read modules_read after each change.");
    expect(read("docs/guides/manage-modules.md")).toContain("read `modules_read` to confirm the new state");
    expect(read("docs/pieces.md")).toContain("Be listed in search | Turn on `seo` with `module_set`, after `modules_read`");
    const guide = read("kernel-rs/konae/src/guide.rs");
    expect(guide).toContain("modules_read answers every module's state");
    expect(guide).toContain("Be listed in search");
  });

  test("platform_guide serves the rendered JSON, and the starter app in the MCP module uses only contract calls", () => {
    const mcp = read("kernel-rs/konae/src/mcp/mod.rs");
    expect(mcp).toContain(`"platform_guide" => super::guide::topic(`);
    expect(read("kernel-rs/konae/src/guide.rs")).toContain(`"sdk" => serde_json::from_str::<Value>(include_str!("sdk-guide.json"))?,`);
    expect(drift(namedCalls(mcp)).notInContract).toEqual([]);
    const guide = JSON.parse(read(renderedPaths.guide)) as { modules: { calls: { call: string }[] }[] };
    expect(drift(guide.modules.flatMap((module) => module.calls.map((call) => call.call.replace(/^miniapp\./, ""))))).toEqual(agreed);
  });
});

describe("the published SDK prefixes every Kernel URL with the page's base path", () => {
  async function sdkOn(pathname: string) {
    const requested: string[] = [];
    const assigned: string[] = [];
    const location = { pathname, search: "", hash: "", assign: (url: string) => assigned.push(url) };
    const window: { miniapp?: Record<string, Record<string, (...args: unknown[]) => Promise<unknown>>> } = {};
    const original = globalThis.fetch;
    globalThis.fetch = (async (url: string, init: RequestInit) => {
      requested.push(String(url));
      const call = JSON.parse(String(init.body));
      if (call.method === "notifications/initialized") return new Response(null, { status: 202 });
      return Response.json({ jsonrpc: "2.0", id: call.id, result: { structuredContent: { result: {} }, isError: false } });
    }) as typeof fetch;
    try {
      new Function("window", "location", "addEventListener", publishedSdk)(window, location, () => {});
      const fileUrl = await window.miniapp!.files.url("file-1");
      await window.miniapp!.actions.call("tasks.feed").catch(() => undefined);
      await window.miniapp!.auth.signIn();
      return { fileUrl, requested, assigned };
    } finally {
      globalThis.fetch = original;
    }
  }

  test("the home and a generated hostname use the root paths", async () => {
    const home = await sdkOn("/");
    expect(home.fileUrl).toBe("/_konae/files/file-1");
    expect(home.requested.length).toBeGreaterThan(0);
    expect(home.requested.every((url) => url === "/_konae/mcp")).toBe(true);
    expect(home.assigned).toEqual(["/_konae/login?returnTo=%2F"]);
  });

  test("a path address uses its /p/<segment> prefix for the endpoint, the file address and sign-in", async () => {
    for (const pathname of ["/p/notes", "/p/notes/", "/p/notes/about/deep.html"]) {
      const onPath = await sdkOn(pathname);
      expect(onPath.fileUrl).toBe("/p/notes/_konae/files/file-1");
      expect(onPath.requested.length).toBeGreaterThan(0);
      expect(onPath.requested.every((url) => url === "/p/notes/_konae/mcp")).toBe(true);
      expect(onPath.assigned).toEqual([`/p/notes/_konae/login?returnTo=${encodeURIComponent(pathname.slice("/p/notes".length) || "/")}`]);
    }
  });

  test("a path that only looks like a prefix keeps the root paths", async () => {
    expect((await sdkOn("/pages/notes")).fileUrl).toBe("/_konae/files/file-1");
    expect((await sdkOn("/p/")).requested.every((url) => url === "/_konae/mcp")).toBe(true);
  });
});

describe("files.upload sends the file's bytes in one request", () => {
  async function uploadOn(pathname: string, putStatus: number, putError = "Use authenticated MCP for platform operations.", direct = false, loseFirstPut = false) {
    const requests: string[] = [];
    const tools: string[] = [];
    let puts = 0;
    const window: { miniapp?: { files: { upload: (file: File) => Promise<{ id: string; url: string }> } } } = {};
    const original = globalThis.fetch;
    globalThis.fetch = (async (url: string, init: RequestInit) => {
      requests.push(`${init.method} ${url}`);
      if (String(url).includes("/_konae/transfers/")) {
        puts++;
        if (direct && loseFirstPut && puts === 1) throw new TypeError("Response lost.");
        if (putStatus !== 200) return Response.json({ error: putError }, { status: putStatus });
        if (direct) return Response.json({ result: { id: "file-1", name: "a.txt" } });
        return Response.json({ result: { transferId: "t-1", complete: true } });
      }
      const call = JSON.parse(String(init.body));
      if (!call.id) return new Response(null, { status: 202 });
      const name = call.params?.name;
      if (name) tools.push(name);
      const result = name === "transfer_begin" ? direct ? { transferId: "t-1", uploadUrl: "/_konae/transfers/t-1" } : { transferId: "t-1", chunkBytes: 65536 } : name === "files_upload" ? { id: "file-1", name: "a.txt" } : {};
      return Response.json({ jsonrpc: "2.0", id: call.id, result: call.method === "tools/call" ? { structuredContent: { result }, isError: false } : {} });
    }) as typeof fetch;
    try {
      new Function("window", "location", "addEventListener", publishedSdk)(window, { pathname }, () => {});
      const stored = await window.miniapp!.files.upload(new File(["hello"], "a.txt", { type: "text/plain" })).catch((error: Error) => error);
      return { stored, requests, tools };
    } finally {
      globalThis.fetch = original;
    }
  }

  test("one PUT carries the bytes, and upload returns the path files.url gives without reading the file back", async () => {
    const { stored, requests, tools } = await uploadOn("/p/notes/", 200);
    expect(stored).toEqual({ id: "file-1", name: "a.txt", url: "/p/notes/_konae/files/file-1" });
    expect(requests).toContain("PUT /p/notes/_konae/transfers/t-1");
    expect(tools).toEqual(["transfer_begin", "files_upload", "transfer_cancel"]);
  });

  test("uses the direct URL and retries a lost PUT response without a cleanup call", async () => {
    const { stored, requests, tools } = await uploadOn("/p/notes/", 200, undefined, true, true);
    expect(stored).toEqual({ id: "file-1", name: "a.txt", url: "/p/notes/_konae/files/file-1" });
    expect(requests.filter((request) => request.startsWith("PUT "))).toEqual([
      "PUT /p/notes/_konae/transfers/t-1", "PUT /p/notes/_konae/transfers/t-1"]);
    expect(tools).toEqual(["transfer_begin"]);
  });

  test("cancels a direct transfer after a refused upload", async () => {
    const { stored, tools } = await uploadOn("/", 413, "File quota reached.", true);
    expect((stored as Error).message).toBe("File quota reached.");
    expect(tools).toEqual(["transfer_begin", "transfer_cancel"]);
  });

  test("a transfer path that answers 404 fails the upload and cancels the transfer", async () => {
    const { stored, tools } = await uploadOn("/", 404, "Not found.");
    expect((stored as Error).message).toBe("Not found.");
    expect(tools).toEqual(["transfer_begin", "transfer_cancel"]);
  });

  test("a refusal of the bytes fails the upload with the Kernel's words and cancels the transfer", async () => {
    const { stored, tools } = await uploadOn("/", 400, "Upload size or SHA-256 mismatch.");
    expect((stored as Error).message).toBe("Upload size or SHA-256 mismatch.");
    expect(tools).toEqual(["transfer_begin", "transfer_cancel"]);
  });
});

describe("files.list returns metadata without opening file transfers", () => {
  test("adds the same-origin URL and calls only files_list", async () => {
    const calls: string[] = [];
    const window: { miniapp?: { files: { list: () => Promise<Array<{ id: string; url: string }>> } } } = {};
    const original = globalThis.fetch;
    globalThis.fetch = (async (_url: string, init: RequestInit) => {
      const request = JSON.parse(String(init.body));
      if (request.method === "notifications/initialized") return new Response(null, { status: 202 });
      if (request.method === "tools/call") {
        const name = request.params.name;
        calls.push(name);
        return Response.json({ jsonrpc: "2.0", id: request.id, result: { structuredContent: { result: [{ id: "file-1", name: "photo.png", size: 10 }] } } });
      }
      return Response.json({ jsonrpc: "2.0", id: request.id, result: {} });
    }) as typeof fetch;
    try {
      new Function("window", "location", "addEventListener", publishedSdk)(window, { pathname: "/p/gallery" }, () => {});
      await expect(window.miniapp!.files.list()).resolves.toEqual([{ id: "file-1", name: "photo.png", size: 10, url: "/p/gallery/_konae/files/file-1" }]);
      expect(calls).toEqual(["files_list"]);
    } finally { globalThis.fetch = original; } });
});
