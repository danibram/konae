import { expect, test } from "bun:test";
import { mkdtemp, mkdir, readFile, readlink, realpath, rm, stat, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { buildLocal, initLocal, localKernel } from "./konae";
import { McpClient } from "../src/mcp/client";

test.skipIf(!process.env.KONAE_RUN_LOCAL_DEV_INTEGRATION)("dev pins the web and Functions through another build and keeps local rows on reload", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "konae-dev-snapshot-"));
  const settings = await initLocal(root, { name: "Dev snapshot", template: "tasks" });
  const put = (relative: string, value: string) => writeFile(path.join(root, relative), value);
  const runner = process.env.KONAE_FUNCTIONS_RUNNER;
  const portReservation = Bun.listen({ hostname: "127.0.0.1", port: 0, socket: { data() {} } });
  const { port } = portReservation;
  portReservation.stop();
  const cli = path.join(import.meta.dir, "konae.ts");
  let child: ReturnType<typeof Bun.spawn> | undefined;
  let log = "";
  let output: Promise<void>[] = [];
  const endpoint = `http://127.0.0.1:${port}/_konae/mcp`;
  const runtime = new McpClient(endpoint, {
    fetch(input, init) {
      const headers = new Headers(init?.headers);
      headers.set("host", `${settings.slug}.localhost:${port}`);
      return fetch(input, { ...init, headers });
    },
  });

  async function response(route: string) {
    const url = `http://127.0.0.1:${port}${route}`;
    return fetch(url, { headers: { Host: `${settings.slug}.localhost:${port}` }, signal: AbortSignal.timeout(2000) });
  }
  async function waitForContent(marker: string, route = "/") {
    let observed = "";
    const deadline = performance.now() + 80_000;
    while (performance.now() < deadline && child?.exitCode === null) {
      try {
        const page = await response(route);
        const body = await page.text();
        if (page.ok && body.includes(marker)) return;
        observed = `HTTP ${page.status} ${body.slice(0, 120)}`;
      } catch {}
      await Bun.sleep(100);
    }
    if (child?.exitCode !== null) await Promise.all(output);
    throw Error(`The development Kernel did not serve ${marker} at ${route}. Exit: ${child?.exitCode}. ${observed}\n${log}`);
  }
  async function assertHandler(marker: string) {
    if (!runner) return;
    const handler = await response("/api/hello");
    const body = await handler.text();
    expect(handler.status, body).toBe(200);
    expect(body).toBe(marker);
  }

  try {
    await put("konae.json", JSON.stringify({
      ...settings, visibility: "public", signupPolicy: { mode: "open", allowlist: [] },
      modules: { ...settings.modules, ...(runner ? { functions: { on: true } } : {}) },
    }));
    await put("app/index.html", "<main>page-a</main>");
    await mkdir(path.join(root, "app/public"), { recursive: true });
    await put("app/public/status.txt", "asset-a");
    const functionSource = (marker: string) => `export function handle() { return new Response(${JSON.stringify(marker)}); }\n`;
    if (runner) {
      await mkdir(path.join(root, "app/functions"));
      await put("app/functions.json", JSON.stringify({ version: 1, functions: {
        hello: { entry: "functions/hello.js", access: "anonymous", mount: "/api/hello", methods: ["GET"], actions: [] },
      } }));
      await put("app/functions/hello.js", functionSource("function-a"));
    }

    const concurrent = path.join(root, "other");
    await mkdir(path.join(concurrent, "app"), { recursive: true });
    await put("other/app/index.html", "<main>page-b</main>");
    if (runner) {
      await mkdir(path.join(concurrent, "app/functions"));
      await put("other/konae.json", await readFile(path.join(root, "konae.json"), "utf8"));
      await put("other/app/functions.json", await readFile(path.join(root, "app/functions.json"), "utf8"));
      await put("other/app/functions/hello.js", functionSource("function-b"));
    }
    const other = await buildLocal(concurrent);

    const cache = path.join(root, "wasm-cache");
    await mkdir(cache, { mode: 0o700 });
    const alias = path.join(root, "alternate");
    await symlink(root, alias, "dir");
    await localKernel(root, settings, { build: false });
    const started = Bun.spawn([process.execPath, "run", cli, "dev", "--reset", "--dir", alias, "--port", String(port), "--events-port", "0"], {
      env: { ...process.env, KONAE_FUNCTIONS_WASM_CACHE: cache },
      stdout: "pipe", stderr: "pipe",
    });
    child = started;
    output = [started.stdout, started.stderr].map(async stream => {
      const decoder = new TextDecoder();
      for await (const chunk of stream) log += decoder.decode(chunk, { stream: true });
    });
    await waitForContent("page-a");
    await runtime.call("actions_invoke", { name: "tasks.create", input: { title: "keep this row" } });

    const { commitBuildGeneration } = await import("./build-generation");
    await commitBuildGeneration(root, other.entries);
    expect(await readFile(path.join(root, "dist/index.html"), "utf8")).toContain("page-b");
    expect(await (await response("/")).text()).toContain("page-a");
    await assertHandler("function-a");

    const appLink = path.join(root, ".konae/kernel/apps", settings.id);
    const originalSnapshot = await readlink(appLink);
    const validSettings = await readFile(path.join(root, "konae.json"), "utf8");
    await put("konae.json", JSON.stringify({ ...JSON.parse(validSettings), signupPolicy: { mode: "invalid" } }));
    for (let attempt = 0; attempt < 400 && !log.includes("The Kernel does not serve this folder."); attempt++) {
      if (child.exitCode !== null) break;
      await Bun.sleep(100);
    }
    expect(log).toContain("The Kernel does not serve this folder.");
    await waitForContent("page-a");
    expect(await readlink(appLink)).toBe(originalSnapshot);
    await assertHandler("function-a");

    await put("konae.json", validSettings);
    await put("app/index.html", "<main>page-c</main>");
    if (runner) await put("app/functions/hello.js", functionSource("function-c"));
    await waitForContent("page-c");
    await assertHandler("function-c");
    expect(await runtime.call("actions_invoke", { name: "tasks.list" })).toEqual([
      expect.objectContaining({ title: "keep this row" }),
    ]);
    expect(await (await response("/status.txt")).text()).toBe("asset-a");
    await put("app/public/status.txt", "asset-b");
    await waitForContent("asset-b", "/status.txt");

    child.kill("SIGINT");
    expect(await child.exited).toBe(130);
    expect(await readlink(appLink)).toBe(await realpath(root));
    await expect(stat(path.join(root, ".konae/dev-snapshots"))).rejects.toMatchObject({ code: "ENOENT" });
  } finally {
    if (child?.exitCode === null) {
      child.kill("SIGTERM");
      await child.exited;
    }
    await rm(root, { recursive: true, force: true });
  }
}, 240_000);
