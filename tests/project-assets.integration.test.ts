import { beforeAll, expect, test } from "bun:test";
import { mkdir, mkdtemp, readFile, rename, rm, symlink, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { configOf, exportLocal, initLocal, publishLocal } from "../scripts/konae";
import { assetBundle, readAssets } from "../scripts/project-assets";
import { pullLocal } from "../scripts/pull";
import { account, appFetch, buildKernel, startKernel } from "./kernel-harness";
import { provideLocalAppDependencies } from "./local-app-deps";

beforeAll(buildKernel, 300_000);

test("CLI publishes assets outside dist and MCP reads the active version", async () => {
  const temp = await mkdtemp(join(tmpdir(), "konae-assets-"));
  const kernel = await startKernel({
    port: 24000 + Math.floor(Math.random() * 4000), data: join(temp, "kernel"),
    setupKey: crypto.randomUUID(), ownerEmail: "assets@owner.test",
  });
  const { owner, url } = kernel;
  try {
    const { token } = await owner.call<{ token: string }>("token_create", { scopes: ["read", "write", "publish", "export_data"], ttlSeconds: 600 });
    const root = join(temp, "app");
    const settings = await initLocal(root, { name: "Asset test", template: "tasks" });
    settings.visibility = "public";
    await writeFile(join(root, "konae.json"), JSON.stringify(settings));
    await provideLocalAppDependencies(root);
    const config = configOf(settings, url);
    const projectId = settings.id;
    const publish = () => publishLocal(root, config, token, () => {});
    const assets = join(root, "assets");
    await mkdir(join(assets, "tiles/0/0"), { recursive: true });
    const binary = Buffer.alloc(33 * 1024 * 1024, 42);
    await writeFile(join(assets, "tiles/0/0/0.pack"), binary);
    await writeFile(join(assets, "Δ.json"), "[1,2]");
    await writeFile(join(assets, "report.csv"), "id,value\n1,2");
    await writeFile(join(assets, "LICENSE"), "Example license");
    const receipt = await publish();
    const host = new URL(receipt.url).hostname;
    expect(await owner.call("project_inspect", { projectId })).not.toHaveProperty("assets");
    const files = async () => (await owner.call<{ assets: Record<string, string> }>("project_inspect", { projectId, includeAssets: true })).assets;
    expect(Object.keys(await files()).sort()).toEqual(["LICENSE", "report.csv", "tiles/0/0/0.pack", "Δ.json"]);
    const report = await appFetch(kernel, host, "/assets/report.csv");
    expect(report.headers.get("content-type")).toContain("text/csv");
    expect(await report.text()).toBe("id,value\n1,2");
    expect(await (await appFetch(kernel, host, "/assets/LICENSE")).text()).toBe("Example license");
    const chunk = await appFetch(kernel, host, "/assets/tiles/0/0/0.pack", { headers: { range: "bytes=10-14" } });
    expect(chunk.status).toBe(206);
    expect(chunk.headers.get("content-type")).toBe("application/octet-stream");
    expect(Buffer.from(await chunk.arrayBuffer())).toEqual(binary.subarray(10, 15));
    expect(await (await appFetch(kernel, host, "/assets/Δ.json")).text()).toBe("[1,2]");
    const bundle = await assetBundle(await readAssets(root), await files());
    expect(bundle!.indexOf(10)).toBe(bundle!.length - 1);
    expect(JSON.parse(new TextDecoder().decode(bundle)).map((file: { reuse: boolean }) => file.reuse)).toEqual([true, true, true, true]);
    await writeFile(join(assets, "Δ.json"), "[3]");
    await publish();
    expect(await (await appFetch(kernel, host, "/assets/Δ.json")).text()).toBe("[3]");
    const exported = join(temp, "export");
    await exportLocal(root, exported, { url, token });
    expect((await readAssets(exported))?.digest).toBe((await readAssets(root))?.digest);
    await writeFile(join(assets, "Δ.json"), "[4]");
    expect((await pullLocal(root, owner, url, projectId)).sourcesInstalled).toBe(false);
    expect(await readFile(join(assets, "Δ.json"), "utf8")).toBe("[4]");
    await rename(assets, join(temp, "saved"));
    await publish();
    expect(Object.keys(await files())).toHaveLength(4);
    await mkdir(assets);
    await publish();
    expect(await files()).toEqual({});
    expect((await appFetch(kernel, host, "/assets/tiles/0/0/0.pack")).status).toBe(404);
    await symlink(join(root, "konae.json"), join(assets, "unsafe.json"));
    await expect(readAssets(root)).rejects.toThrow("Symbolic links");
  } finally {
    await kernel.stop();
    await rm(temp, { recursive: true, force: true });
  }
}, 180_000);

test("owner MCP checks the project and index before activating private assets", async () => {
  const data = await mkdtemp(join(tmpdir(), "konae-private-assets-"));
  const kernel = await startKernel({ data, port: 29000 + Math.floor(Math.random() * 2000), setupKey: crypto.randomUUID(), ownerEmail: "private@owner.test" });
  const { owner } = kernel;
  try {
    const projectId = "app_private_assets";
    const name = "Private assets";
    const visibility = "private";
    const email = "member@app.test";
    const other = "app_other_assets";
    for (const id of [projectId, other]) {
      await owner.call("project_create", { projectId: id, name });
      await owner.call("project_inspect", { projectId: id });
    }
    const payload = {
      project: { id: projectId, name, slug: "private-assets", manifest: { version: 1, visibility }, files: {
        "schema.sql": "CREATE TABLE IF NOT EXISTS notes(id INTEGER PRIMARY KEY);",
        "actions.json": JSON.stringify({ version: 1, actions: {} }),
      } },
      visibility, artifact: { version: 1, entrypoint: "index.html", files: { "index.html": "<!doctype html><main>Private</main><audio src='/assets/sample.ogg'></audio>" } },
    };
    const upload = await owner.upload(Buffer.from(JSON.stringify({ ...payload, initialSignupPolicy: { mode: "allowlist", allowlist: [email] } })), projectId);
    const bytes = Buffer.from("audio");
    const sha256 = new Bun.CryptoHasher("sha256").update(bytes).digest("hex");
    const pack = (path: string, digest = sha256) => Buffer.concat([Buffer.from(JSON.stringify([{ path, sha256: digest, size: bytes.length }]) + "\n"), bytes]);
    const plan = (assetsTransferId: string) => owner.call<{ planId: string }>("release_plan", { transferId: upload.transferId, assetsTransferId, observedSourcesRevision: 0 });
    for (const [id, bundle, message] of [
      [projectId, pack("other.ogg"), "assets/sample.ogg"],
      [other, pack("sample.ogg"), "for this project"],
      [projectId, pack("../escape.mp3"), "Invalid assets/"],
      [projectId, pack("code.js"), "Invalid assets/"],
      [projectId, pack("bad.mp3", "0".repeat(64)), "SHA-256 mismatch"],
    ] as const) {
      const transfer = await owner.upload(bundle, id, "assets");
      await expect(plan(transfer.transferId)).rejects.toThrow(message);
      await owner.cancel(transfer.transferId);
    }
    const asset = await owner.upload(pack("sample.ogg"), projectId, "assets");
    const { planId } = await plan(asset.transferId);
    expect(await owner.call("project_inspect", { projectId, includeAssets: true })).toHaveProperty("assets", {});
    const { hostname } = await owner.call<{ hostname: string }>("release_apply", { planId });
    expect(await owner.call("project_inspect", { projectId, includeAssets: true })).toMatchObject({ assets: { "sample.ogg": sha256 } });
    const route = "/assets/sample.ogg";
    expect(await (await appFetch(kernel, hostname, route)).text()).not.toBe("audio");
    const cookie = await account(kernel, hostname, "signup", email);
    const response = await appFetch(kernel, hostname, route, { headers: { cookie } });
    expect(response.headers.get("content-type")).toBe("audio/ogg");
    expect(await response.text()).toBe("audio");
    const broken = await owner.upload(Buffer.from(JSON.stringify(payload)), projectId);
    const empty = await owner.upload(Buffer.from("[]\n"), projectId, "assets");
    await expect(owner.call("project_import", {
      projectId, replace: "sources", transferId: broken.transferId, assetsTransferId: empty.transferId,
    })).rejects.toThrow("assets/sample.ogg");
    expect(await (await appFetch(kernel, hostname, route, { headers: { cookie } })).text()).toBe("audio");
    await owner.cancel(broken.transferId);
    payload.artifact.files["index.html"] = "<!doctype html><main>Private</main>";
    const replacement = await owner.upload(Buffer.from(JSON.stringify(payload)), projectId);
    const imported = await owner.call<{ imported: boolean; backup: { id: string } }>("project_import", {
      projectId, replace: "sources", transferId: replacement.transferId, assetsTransferId: empty.transferId,
    });
    expect(imported.imported).toBe(true);
    expect((await appFetch(kernel, hostname, route, { headers: { cookie } })).status).toBe(404);
    await owner.call("database_execute", { projectId, operation: "restore-backup", input: { backupId: imported.backup.id } });
    expect(await (await appFetch(kernel, hostname, route, { headers: { cookie } })).text()).toBe("audio");
  } finally {
    await kernel.stop();
    await rm(data, { recursive: true, force: true });
  }
}, 120_000);
