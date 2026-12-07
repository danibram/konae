import { afterEach, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdir, mkdtemp, readFile, rename, rm, stat, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import type { McpClient } from "../src/mcp/client";
import { createTar } from "../src/lib/tar";
import { PULL_DIRECTORY, pullLocal } from "./pull";
import { settingsDigest } from "./settings-digest";
import { sourceRevisionScope } from "./source-revision";
import { exportDirectories, fingerprintSourceTree, readSourceTree } from "./source-tree";

let root: string | undefined;
afterEach(async () => { if (root) await rm(root, { recursive: true, force: true }); root = undefined; });

describe("pull source tree", () => {
  const url = "http://localhost";
  const id = "app_1";
  const settings = { id, name: "App", slug: "app", manifest: {} };

  function remoteTree(directories: string[], page = "Page") {
    const tar = createTar([{ path: "konae.json", contents: JSON.stringify(settings) }, { path: "app/index.html", contents: page }]);
    const folder = { transferId: "folder", size: tar.length, sha256: createHash("sha256").update(tar).digest("hex"), chunkBytes: 65_536 };
    const manifest = {
      format: "konae-package", version: 1, packageId: "pkg_source_tree", createdAt: 1, deploymentId: id, projectId: id,
      visibility: "private", publishedRevision: 2, sourcesRevision: 2, modules: { actions: { on: false } }, contents: [], excluded: [],
    };
    return {
      async call(name: string) {
        if (name === "project_inspect") return { deployment: { id } };
        if (name === "project_export") return { manifest, downloads: {}, folder };
        if (name === "project_sources_read") return { revision: 2, project: { ...settings, directories } };
        if (name === "transfer_read") return { data: Buffer.from(tar).toString("base64"), offset: 0, nextOffset: tar.length };
        throw Error(`Unexpected MCP call ${name}`);
      },
      async cancel() {},
    } as unknown as McpClient;
  }

  test.each(["current", "legacy"] as const)("preserves a local empty directory with a %s marker", async (format) => {
    root = await mkdtemp(path.join(tmpdir(), "konae-pull-tree-"));
    await mkdir(path.join(root, "app"));
    await writeFile(path.join(root, "app/index.html"), "Page");
    await writeFile(path.join(root, "konae.json"), JSON.stringify(settings));
    const { sourceDigest, treeDigest } = await fingerprintSourceTree(await readSourceTree(path.join(root, "app")));
    await mkdir(path.join(root, ".konae"));
    await writeFile(path.join(root, ".konae/source-revision.json"), JSON.stringify({
      ...sourceRevisionScope(url, id), sourcesRevision: 1, settingsDigest: settingsDigest(settings),
      sourceDigest, ...(format === "current" ? { treeDigest } : {}),
    }));
    await mkdir(path.join(root, "app/local/empty"), { recursive: true });

    const pulled = await pullLocal(root, remoteTree(["remote/empty"]), url, id);

    expect(pulled.sourcesInstalled).toBe(false);
    expect((await stat(path.join(root, "app/local/empty"))).isDirectory()).toBe(true);
    expect((await stat(path.join(root, PULL_DIRECTORY, "app/remote/empty"))).isDirectory()).toBe(true);
  });

  test("installs remote empty directories when the previous source tree is intact", async () => {
    root = await mkdtemp(path.join(tmpdir(), "konae-pull-tree-"));
    await mkdir(path.join(root, "app/old/empty"), { recursive: true });
    await writeFile(path.join(root, "app/index.html"), "Page");
    await writeFile(path.join(root, "konae.json"), JSON.stringify(settings));
    const old = await fingerprintSourceTree(await readSourceTree(path.join(root, "app")));
    await mkdir(path.join(root, ".konae"));
    await writeFile(path.join(root, ".konae/source-revision.json"), JSON.stringify({
      ...sourceRevisionScope(url, id), sourcesRevision: 1, settingsDigest: settingsDigest(settings), ...old,
    }));

    const pulled = await pullLocal(root, remoteTree(["remote/empty"]), url, id);

    expect(pulled.sourcesInstalled).toBe(true);
    const installed = await readSourceTree(path.join(root, "app"));
    expect(installed.directories).toEqual(["remote", "remote/empty"]);
    const marker = JSON.parse(await readFile(path.join(root, ".konae/source-revision.json"), "utf8"));
    expect(marker).toMatchObject({ sourcesRevision: 2, ...await fingerprintSourceTree(installed) });
  });

  test("restores the previous files when the source marker cannot be installed", async () => {
    root = await mkdtemp(path.join(tmpdir(), "konae-pull-tree-"));
    await mkdir(path.join(root, "app"));
    await writeFile(path.join(root, "app/index.html"), "Local page");
    const localSettings = { ...settings, name: "Local name" };
    await writeFile(path.join(root, "konae.json"), JSON.stringify(localSettings));
    const markerPath = path.join(root, ".konae/source-revision.json");
    const old = await fingerprintSourceTree(await readSourceTree(path.join(root, "app")));
    const marker = JSON.stringify({
      ...sourceRevisionScope(url, id), sourcesRevision: 1, settingsDigest: settingsDigest(localSettings), ...old,
    });
    await mkdir(path.join(root, PULL_DIRECTORY), { recursive: true });
    const previousPull = path.join(root, PULL_DIRECTORY, "previous");
    await writeFile(previousPull, "Previous snapshot");
    await writeFile(markerPath, marker);

    await expect(pullLocal(root, remoteTree([], "Remote page"), url, id, {
      async rename(from, to) {
        if (to === markerPath && path.basename(from).startsWith(".source-revision-staged-")) {
          throw Error("Could not install source marker.");
        }
        await rename(from, to);
      },
    })).rejects.toThrow("Could not install source marker.");

    expect(await readFile(path.join(root, "app/index.html"), "utf8")).toBe("Local page");
    expect(await readFile(path.join(root, "konae.json"), "utf8")).toBe(JSON.stringify(localSettings));
    expect(await readFile(previousPull, "utf8")).toBe("Previous snapshot");
    expect(await readFile(markerPath, "utf8")).toBe(marker);
  });

  test.each(["clean", "added empty directory"] as const)("reads a previous managed publication marker with %s", async state => {
    root = await mkdtemp(path.join(tmpdir(), "konae-pull-tree-"));
    await mkdir(path.join(root, "app/public"), { recursive: true });
    await writeFile(path.join(root, "app/public/index.html"), "Old");
    await writeFile(path.join(root, "konae.json"), JSON.stringify(settings));
    const snapshot = await readSourceTree(path.join(root, "app"));
    const old = await fingerprintSourceTree({ ...snapshot, directories: exportDirectories(undefined, snapshot) ?? [] });
    await mkdir(path.join(root, ".konae"));
    await writeFile(path.join(root, ".konae/source-revision.json"), JSON.stringify({
      ...sourceRevisionScope(url, id), sourcesRevision: 1, settingsDigest: settingsDigest(settings), ...old,
    }));
    if (state === "added empty directory") await mkdir(path.join(root, "app/new"));

    const pulled = await pullLocal(root, remoteTree([], "Remote"), url, id);

    expect(pulled.sourcesInstalled).toBe(state === "clean");
    const local = await readSourceTree(path.join(root, "app"));
    expect(local.files).toEqual(state === "clean" ? { "index.html": "Remote" } : { "public/index.html": "Old" });
    if (state === "added empty directory") expect(local.directories).toContain("new");
  });

  test("upgrades a legacy marker when the tree has no unrecorded local directories", async () => {
    root = await mkdtemp(path.join(tmpdir(), "konae-pull-tree-"));
    await mkdir(path.join(root, "app"));
    await writeFile(path.join(root, "app/index.html"), "Page");
    await writeFile(path.join(root, "konae.json"), JSON.stringify(settings));
    const { sourceDigest } = await fingerprintSourceTree(await readSourceTree(path.join(root, "app")));
    await mkdir(path.join(root, ".konae"));
    await writeFile(path.join(root, ".konae/source-revision.json"), JSON.stringify({
      ...sourceRevisionScope(url, id), sourcesRevision: 1, settingsDigest: settingsDigest(settings), sourceDigest,
    }));

    const pulled = await pullLocal(root, remoteTree(["remote/empty"], "Remote page"), url, id);

    expect(pulled.sourcesInstalled).toBe(true);
    expect(await readFile(path.join(root, "app/index.html"), "utf8")).toBe("Remote page");
    expect((await stat(path.join(root, "app/remote/empty"))).isDirectory()).toBe(true);
    const installed = await readSourceTree(path.join(root, "app"));
    const marker = JSON.parse(await readFile(path.join(root, ".konae/source-revision.json"), "utf8"));
    expect(marker).toMatchObject({ sourcesRevision: 2, ...await fingerprintSourceTree(installed) });
  });
});

describe("data-only pull", () => {
  test("refreshes staged data without reading or replacing local sources and base markers", async () => {
    root = await mkdtemp(path.join(tmpdir(), "konae-data-only-"));
    const data = new TextEncoder().encode("remote database snapshot");
    const sha256 = createHash("sha256").update(data).digest("hex");
    const manifest = {
      format: "konae-package", version: 1, packageId: "pkg_new", createdAt: Date.now(), deploymentId: "dep_1", projectId: "app_1",
      visibility: "private", publishedRevision: 8, sourcesRevision: 42,
      contents: [{ name: "database", size: data.length, sha256 }], excluded: [],
    };
    const calls: string[] = [];
    const client = {
      async call(name: string) {
        calls.push(name);
        if (name === "project_inspect") return { deployment: { id: "dep_1" } };
        if (name === "project_export") return { manifest, downloads: { database: { transferId: "transfer_1", size: data.length, sha256, chunkBytes: 65_536 } } };
        if (name === "transfer_read") return { data: Buffer.from(data).toString("base64"), offset: 0, nextOffset: data.length };
        throw Error(`Unexpected MCP call ${name}`);
      },
      async cancel() {},
    } as unknown as McpClient;

    const before = {
      app: new TextEncoder().encode("local source"), settings: new TextEncoder().encode("local settings"),
      marker: new TextEncoder().encode('{"sourceDigest":"local base"}'),
    };
    await mkdir(path.join(root, "app"));
    await mkdir(path.join(root, ".konae/pull/app"), { recursive: true });
    await mkdir(path.join(root, ".konae/pull/data"), { recursive: true });
    await writeFile(path.join(root, "app/index.js"), before.app);
    await writeFile(path.join(root, "konae.json"), before.settings);
    await writeFile(path.join(root, ".konae/source-revision.json"), before.marker);
    await writeFile(path.join(root, ".konae/pull/app/index.js"), "staged source stays");
    const priorManifest = { ...manifest, packageId: "pkg_old", sourcesRevision: 7 };
    await writeFile(path.join(root, PULL_DIRECTORY, "pull.json"), JSON.stringify({ manifest: priorManifest, from: "http://localhost", at: 10, snapshotId: "snapshot_old", sourcesRevision: 7, sourceDigest: "old-source-digest" }));
    await writeFile(path.join(root, PULL_DIRECTORY, "folder.tar"), "old source archive");
    await writeFile(path.join(root, PULL_DIRECTORY, "identity.sqlite"), "stale identity component");
    await writeFile(path.join(root, ".konae/pull/data/database.sqlite"), "old snapshot");

    const pulled = await pullLocal(root, client, "http://localhost", "app_1", { dataOnly: true });

    expect(pulled.dataOnly).toBe(true);
    expect(typeof pulled.snapshotId).toBe("string");
    expect(calls).not.toContain("project_sources_read");
    expect(await readFile(path.join(root, "app/index.js"))).toEqual(before.app);
    expect(await readFile(path.join(root, "konae.json"))).toEqual(before.settings);
    expect(await readFile(path.join(root, ".konae/source-revision.json"))).toEqual(before.marker);
    expect(await readFile(path.join(root, PULL_DIRECTORY, "app/index.js"), "utf8")).toBe("staged source stays");
    expect(await readFile(path.join(root, PULL_DIRECTORY, "data/database.sqlite"))).toEqual(data);
    expect(await readFile(path.join(root, PULL_DIRECTORY, "database.sqlite"))).toEqual(data);
    expect(await readFile(path.join(root, PULL_DIRECTORY, "folder-baseline.tar"), "utf8")).toBe("old source archive");
    expect(await readFile(path.join(root, PULL_DIRECTORY, "identity.sqlite")).then(() => "present", () => "absent")).toBe("absent");
    expect(JSON.parse(await readFile(path.join(root, PULL_DIRECTORY, "pull.json"), "utf8")).sourceBaseline).toEqual({ packageId: "pkg_old", sourceDigest: "old-source-digest", sourcesRevision: 7, capturedAt: 10 });
  });
});
