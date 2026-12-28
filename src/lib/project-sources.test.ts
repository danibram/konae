import { describe, expect, test } from "bun:test";
import { checksum, decodeBase64, encodeBase64 } from "../mcp/client";
import { ProjectSources, sourceSavePayload } from "./project-sources";
import { projectEntries, projectPurpose } from "../components/project-list";
import { changesNotDeployed } from "../deployments/deployed-changes";
import { cachedSourceDigest } from "../deployments/source-digest";
import { relativeTime } from "./relative-time";
import type { MiniAppProject } from "./types";

const project = (files: Record<string, string>): MiniAppProject => ({ id: "p", name: "P", slug: "p", files, directories: [], manifest: { version: 1, visibility: "private" }, updatedAt: 1 });

function sourceFixture(tool: (name: string, args: Record<string, unknown>) => unknown) {
  const calls: string[] = [];
  const fetcher: typeof fetch = async (_input, init = {}) => {
    const request = JSON.parse(String(init.body)) as { id: string; method: string; params: { name: string; arguments: Record<string, unknown> } };
    if (request.method === "initialize") return Response.json({ jsonrpc: "2.0", id: request.id, result: { protocolVersion: "2025-11-25" } });
    if (request.method === "notifications/initialized") return new Response(null, { status: 202 });
    const { name, arguments: args } = request.params;
    calls.push(name);
    const result = name === "transfer_begin" ? { transferId: "upload", size: 1, sha256: "0".repeat(64), chunkBytes: 512 }
      : await tool(name, args);
    return Response.json({ jsonrpc: "2.0", id: request.id, result: { structuredContent: { result: result ?? {} } } });
  };
  return { calls, sources: new ProjectSources("owner", "/mcp", fetcher) };
}

describe("source observation", () => {
  test.each([1, 2])("caches a new project only if inspection confirms revision 1, with observed revision %i", async (observedRevision) => {
    const draft = project({ "index.html": "Draft" });
    const { calls, sources } = sourceFixture((name) => {
      if (name === "project_create") return { id: draft.id, sourcesRevision: 1 };
      if (name === "project_inspect") return { project: { id: draft.id }, sourcesRevision: observedRevision };
    });
    if (observedRevision === 1) {
      await expect(sources.save(draft)).resolves.toBe(1);
      expect(sources.document(draft.id)).toEqual(draft);
    } else {
      await expect(sources.save(draft)).rejects.toThrow("The project inspection did not confirm");
      expect(sources.document(draft.id)).toBeUndefined();
      expect(sources.revision(draft.id)).toBeUndefined();
    }
    expect(calls.slice(-3)).toEqual(["project_create", "transfer_cancel", "project_inspect"]);
  });

  test("retries inspection of the same acknowledged creation", async () => {
    const draft = project({ "index.html": "Draft" });
    let inspections = 0;
    const { calls, sources } = sourceFixture((name) => {
      if (name === "project_create") return { id: draft.id, sourcesRevision: 1 };
      if (name === "project_inspect") {
        if (inspections++ === 0) throw new Error("Inspection unavailable");
        return { project: { id: draft.id }, sourcesRevision: 1 };
      }
    });
    await expect(sources.save(draft)).rejects.toThrow("The project inspection did not confirm");
    expect(sources.document(draft.id)).toBeUndefined();
    await expect(sources.save(draft)).resolves.toBe(1);
    expect(sources.document(draft.id)).toEqual(draft);
    expect(calls.filter((name) => name.startsWith("project_"))).toEqual(["project_create", "project_inspect", "project_inspect"]);
  });

  test.each([
    ["the server saved it", true],
    ["another tab changed the app", false],
  ])("a save without an answer is settled by reading the app back: %s", async (_case, ours) => {
    const first = project({ "app.js": "1" });
    const lost = project({ "app.js": "2" });
    const stored = new TextEncoder().encode(JSON.stringify(ours ? { ...lost, updatedAt: 9 } : project({ "app.js": "theirs" })));
    const sha256 = await checksum(stored);
    const expected: unknown[] = [];
    const { sources } = sourceFixture((name, args) => {
      if (name === "project_create") return { id: first.id, sourcesRevision: 1 };
      if (name === "project_inspect") return { project: { id: first.id }, sourcesRevision: 1 };
      if (name === "project_sources_read") return { revision: 2, transfer: { transferId: "read", size: stored.length, sha256, chunkBytes: 1 << 20 } };
      if (name === "transfer_read") return { data: encodeBase64(stored), offset: 0, nextOffset: stored.length };
      if (name !== "project_sources_save") return;
      expected.push(args.expectedRevision);
      if (expected.length === 1) throw new TypeError("connection lost");
      if (args.expectedRevision !== 2) throw new Error("Source revision conflict");
      return { revision: 3 };
    });
    await sources.save(first);
    await expect(sources.save(lost)).rejects.toThrow("Konae did not answer");
    expect(sources.awaitsAnswer(first.id)).toBe(true);
    const next = project({ "app.js": "3" });
    if (ours) await expect(sources.save(next)).resolves.toBe(3);
    else await expect(sources.save(next)).rejects.toThrow("Source revision conflict");
    expect(expected).toEqual([1, ours ? 2 : 1]);
    expect(sources.awaitsAnswer(first.id)).toBe(false);
  });

  test("an absence that arrives after a newer document does not erase the cache", async () => {
    const draft = project({ "index.html": "Draft" });
    let startRead!: () => void;
    let releaseRead!: () => void;
    const readStarted = new Promise<void>((resolve) => { startRead = resolve; });
    const heldRead = new Promise<void>((resolve) => { releaseRead = resolve; });
    const { sources } = sourceFixture(async (name) => {
      if (name === "project_sources_read") {
        startRead();
        await heldRead;
        return { revision: 0, transfer: null };
      }
    });
    const reading = sources.loadProject(draft.id);
    await readStarted;
    sources.markPublished(draft.id, 6, draft);
    releaseRead();
    await expect(reading).resolves.toEqual(draft);
    expect(sources.revision(draft.id)).toBe(6);
  });

  test("concurrent reads of the same missing sources agree", async () => {
    const { sources } = sourceFixture(() => ({ revision: 0, transfer: null }));
    await expect(Promise.all([sources.loadProject("p"), sources.loadProject("p")])).resolves.toEqual([null, null]);
    expect(sources.hasSources("p")).toBe(false);
  });

  test("observing saved sources leaves the cache untouched and releases the transfer once", async () => {
    const saved = project({ "index.html": "Saved" });
    const cached = project({ "index.html": "Cached" });
    const bytes = new TextEncoder().encode(JSON.stringify(saved));
    const transfer = { transferId: "read", size: bytes.length, sha256: await checksum(bytes), chunkBytes: 512 };
    const { calls, sources } = sourceFixture((name) => {
      if (name === "project_sources_read") return { revision: 6, transfer };
      if (name === "transfer_read") return { offset: 0, nextOffset: bytes.length, data: encodeBase64(bytes) };
    });
    sources.markPublished(saved.id, 5, cached);
    await expect(sources.observeSaved(saved.id)).resolves.toEqual({ revision: 6, project: saved });
    expect(sources.revision(saved.id)).toBe(5);
    expect(sources.document(saved.id)).toBe(cached);
    expect(calls).toEqual(["project_sources_read", "transfer_read", "transfer_cancel"]);
  });

  test("a slower source download cannot replace a newer delta base", async () => {
    const older = project({ "index.html": "Old", "assets/photo.bin": "AAH/" });
    const newer = { ...project({ "index.html": "New", "assets/photo.bin": "AAI/" }), encodings: { "assets/photo.bin": "base64" as const } };
    const olderBytes = new TextEncoder().encode(JSON.stringify(older));
    const newerBytes = new TextEncoder().encode(JSON.stringify(newer));
    const transfers = await Promise.all([olderBytes, newerBytes].map(async (bytes, index) => ({
      transferId: `read-${index}`, size: bytes.length, sha256: await checksum(bytes), chunkBytes: 512,
    })));
    let startOlder!: () => void;
    let releaseOlder!: () => void;
    const olderStarted = new Promise<void>((resolve) => { startOlder = resolve; });
    const heldOlder = new Promise<void>((resolve) => { releaseOlder = resolve; });
    let reads = 0;
    let uploaded: unknown;
    const { sources } = sourceFixture(async (name, args) => {
      if (name === "project_sources_read") {
        const index = reads++;
        return { revision: 5 + index, transfer: transfers[index] };
      }
      if (name === "transfer_read") {
        const bytes = args.transferId === "read-0" ? olderBytes : newerBytes;
        if (bytes === olderBytes) { startOlder(); await heldOlder; }
        return { offset: 0, nextOffset: bytes.length, data: encodeBase64(bytes) };
      }
      if (name === "transfer_write") uploaded = JSON.parse(new TextDecoder().decode(decodeBase64(String(args.data))));
      if (name === "project_sources_save") {
        expect(args.expectedRevision).toBe(6);
        return { revision: 7 };
      }
    });
    const first = sources.loadProject(newer.id);
    await olderStarted;
    try { await expect(sources.loadProject(newer.id)).resolves.toEqual(newer); }
    finally { releaseOlder(); }
    await expect(first).resolves.toEqual(newer);
    const edited = { ...newer, files: { ...newer.files, "index.html": "Edited" } };
    await expect(sources.save(edited)).resolves.toBe(7);
    expect(uploaded).toMatchObject({ format: "delta", files: { "index.html": "Edited" } });
    expect(Object.keys((uploaded as { files: object }).files)).toEqual(["index.html"]);
  });

  test("a listing cannot make an earlier draft writable against a newer revision", async () => {
    const draft = project({ "index.html": "Draft" });
    const { calls, sources } = sourceFixture((name) => {
      if (name === "projects_list") return { projects: [{ project: draft, sources: draft, sourcesRevision: 6 }] };
    });
    sources.markPublished(draft.id, 5, draft);
    await sources.load();
    expect(sources.revision(draft.id)).toBe(6);
    expect(sources.document(draft.id)).toBeUndefined();
    await expect(sources.save(draft)).rejects.toThrow("Saved sources changed before this draft could be saved");
    expect(calls).toEqual(["projects_list"]);
  });

  test("retries listing a deleted project without repeating the acknowledged delete", async () => {
    let listReads = 0;
    const { calls, sources } = sourceFixture((name) => {
      if (name !== "projects_list") return;
      if (listReads++ === 0) throw new Error("Cannot list projects");
      return { projects: [] };
    });
    const draft = project({ "index.html": "Draft" });
    sources.markPublished(draft.id, 1, draft);
    await expect(sources.deleteProject(draft.id, draft.name)).rejects.toThrow("Cannot list projects");
    expect(sources.document(draft.id)).toEqual(draft);
    await sources.deleteProject(draft.id, draft.name);
    expect(sources.document(draft.id)).toBeUndefined();
    expect(calls).toEqual(["project_delete", "projects_list", "projects_list"]);
  });
});

describe("pinned recovered source saves", () => {
  test("a delta includes the initial settings selected for the reviewed candidate", () => {
    const previous = project({ "index.html": "old" });
    const initialSettings = { signupPolicy: { mode: "invitation" as const, allowlist: [] } };
    const candidate = { ...project({ "index.html": "new" }), initialSettings };
    expect(sourceSavePayload(previous, candidate, 5, 5, true)).toMatchObject({
      format: "delta", metadata: { initialSettings }, files: { "index.html": "new" } });
  });

  test("a delta includes encoding changes in both directions even when the file strings match", () => {
    const files = { "a.bin": "AQ==", "b.txt": "Ag==", "same.txt": "unchanged" };
    const previous = { ...project(files), encodings: { "b.txt": "base64" as const } };
    const next = { ...project(files), encodings: { "a.bin": "base64" as const } };
    expect(sourceSavePayload(previous, next, 2, 2, true)).toEqual({
      format: "delta", metadata: expect.anything(), files: { "a.bin": "AQ==", "b.txt": "Ag==" },
      encodings: { "a.bin": "base64" }, removedPaths: [],
    });
  });

  test("uses a delta only when its base is the pinned source revision", () => {
    const previous = project({ "index.html": "old", "gone.js": "remove" });
    const candidate = project({ "index.html": "new" });
    const delta = sourceSavePayload(previous, candidate, 5, 5, true) as any;
    expect(delta.format).toBe("delta");
    expect(delta.files).toEqual({ "index.html": "new" });
    expect(delta.removedPaths).toEqual(["gone.js"]);
    const fullAfterNewerTab = sourceSavePayload(previous, candidate, 6, 5, true);
    expect(fullAfterNewerTab).toEqual(candidate);
    const fullWhenPinnedBaseWasNotLoaded = sourceSavePayload(undefined, candidate, 5, 5, true);
    expect(fullWhenPinnedBaseWasNotLoaded).toEqual(candidate);
  });

  test("an identical cached draft cannot satisfy a different pinned revision", async () => {
    const draft = project({ "index.html": "Same bytes" });
    const { calls, sources } = sourceFixture((name, args) => {
      if (name !== "project_sources_save") return;
      expect(args.expectedRevision).toBe(5);
      throw new Error("The project sources changed.");
    });
    sources.markPublished(draft.id, 6, draft);
    await expect(sources.saveExpected(draft, 5)).rejects.toThrow("The project sources changed.");
    expect(calls).toContain("project_sources_save");
  });

  test("a queued same-tab hand edit is kept ahead of a recovered proposal", async () => {
    let releaseTransfer!: () => void;
    let transferStarted!: () => void;
    const started = new Promise<void>((resolve) => transferStarted = resolve);
    const gate = new Promise<void>((resolve) => releaseTransfer = resolve);
    let saveRevision = 5;
    let transferCount = 0;
    const fetcher: typeof fetch = async (_input, init = {}) => {
      const request = JSON.parse(String(init.body)) as { id: string; method: string; params?: { name?: string } };
      if (request.method === "initialize") return Response.json({ jsonrpc: "2.0", id: request.id, result: { protocolVersion: "2025-11-25" } });
      if (request.method === "notifications/initialized") return new Response(null, { status: 202 });
      const name = request.params?.name;
      let result: unknown = {};
      if (name === "transfer_begin") {
        transferCount += 1;
        if (transferCount === 1) { transferStarted(); await gate; }
        result = { transferId: `transfer-${transferCount}`, size: 1, sha256: "0".repeat(64), chunkBytes: 4 };
      } else if (name === "transfer_write" || name === "transfer_complete" || name === "transfer_cancel") result = {};
      else if (name === "project_sources_save") result = { revision: ++saveRevision };
      return Response.json({ jsonrpc: "2.0", id: request.id, result: { structuredContent: { result } } });
    };
    const sources = new (await import("./project-sources")).ProjectSources("owner", "/mcp", fetcher);
    const base = project({ "index.html": "base" });
    sources.markPublished("p", 5, base);
    const handEditA = project({ "index.html": "hand edit A" });
    const handEditB = project({ "index.html": "hand edit B" });
    const recovered = project({ "index.html": "recovered candidate" });
    const first = sources.save(handEditA);
    await started;
    const queuedHandEdit = sources.save(handEditB);
    await expect(sources.saveExpected(recovered, 5)).rejects.toThrow("A hand-edited source save is already queued");
    releaseTransfer();
    await expect(first).resolves.toBe(6);
    await expect(queuedHandEdit).resolves.toBe(7);
    expect(transferCount).toBe(2);
    expect(saveRevision).toBe(7);
  });
});

describe("project list metadata batch", () => {
  test("a published project with no edit timestamp shows neither 1970 nor a false change", async () => {
    const saved = project({ "index.html": "Published" });
    const deployment = { manifest: saved.manifest, sourceDigest: await cachedSourceDigest(saved), createdAt: 1797076800000 };
    const { sources } = sourceFixture(() => ({ projects: [{
      project: saved, sources: { id: saved.id, name: saved.name, slug: saved.slug, manifest: saved.manifest, updatedAt: 0 },
      sourcesRevision: 1, deployment,
    }] }));
    const { projects, missing, deployments } = await sources.load();
    const [entry] = projectEntries(projects, missing, deployments);
    const [card] = projects;
    expect({
      edited: entry.editedAt === undefined ? undefined : relativeTime(entry.editedAt),
      undeployed: changesNotDeployed(card, entry.deployment, await cachedSourceDigest(card)),
    }).toEqual({ edited: undefined, undeployed: false });
  });

  test("loads source metadata and deployments with one tool call and keeps missing sources", async () => {
    const toolCalls: string[] = [];
    const fetcher: typeof fetch = async (_input, init = {}) => {
      const request = JSON.parse(String(init.body)) as { id: string; method: string; params?: { name?: string } };
      if (request.method === "initialize") return Response.json({ jsonrpc: "2.0", id: request.id, result: { protocolVersion: "2025-11-25" } });
      if (request.method === "notifications/initialized") return new Response(null, { status: 202 });
      const name = request.params?.name ?? "";
      toolCalls.push(name);
      const result = name === "projects_list" ? { projects: [
        { project: { id: "saved", name: "Registry name", slug: "registry" }, sources: { id: "saved", name: "Saved name", slug: "saved", directories: ["docs"], manifest: { version: 1, visibility: "public" }, updatedAt: 12, purpose: "Rota &amp; <b>" }, sourcesRevision: 4, deployment: { id: "deployment-1" } },
        { project: { id: "old", name: "Old project", slug: "old" }, sources: null, sourcesRevision: 0, deployment: null },
      ] } : name === "project_sources_read" ? { revision: 0, transfer: null } : {};
      return Response.json({ jsonrpc: "2.0", id: request.id, result: { structuredContent: { result } } });
    };
    const sources = new (await import("./project-sources")).ProjectSources("owner", "/mcp", fetcher);

    const loaded = await sources.load();

    expect(toolCalls).toEqual(["projects_list"]);
    expect(loaded.projects).toEqual([{
      id: "saved", name: "Saved name", slug: "saved", files: {}, encodings: {}, directories: ["docs"],
      metadataOnly: { visibility: "public" },
      manifest: { version: 1, visibility: "public" }, updatedAt: 12, purpose: "Rota &amp; <b>" }]);
    expect(projectPurpose(loaded.projects[0])).toBe("Rota & <b>");
    expect(projectPurpose({ ...loaded.projects[0], purpose: undefined })).toBe("");
    expect(projectPurpose({ ...loaded.projects[0], files: { "index.html": '<body data-purpose="Fresh edit">' } })).toBe("Fresh edit");
    expect(loaded.missing).toEqual([{ id: "old", name: "Old project", slug: "old", manifest: { version: 1, visibility: "private" } }]);
    expect(loaded.deployments).toEqual({ saved: { id: "deployment-1" } });
    expect(sources.revision("saved")).toBe(4);
    expect(sources.revision("old")).toBe(0);
    expect(await sources.loadProject("saved")).toBeNull();
    expect(sources.revision("saved")).toBe(0);
    expect(sources.hasSources("saved")).toBe(false);
    expect(toolCalls).toEqual(["projects_list", "project_sources_read"]);
  });

  test("falls back when an older server rejects the batch argument", async () => {
    const toolCalls: string[] = [];
    const fetcher: typeof fetch = async (_input, init = {}) => {
      const request = JSON.parse(String(init.body)) as { id: string; method: string; params?: { name?: string; arguments?: Record<string, unknown> } };
      if (request.method === "initialize") return Response.json({ jsonrpc: "2.0", id: request.id, result: { protocolVersion: "2025-11-25" } });
      if (request.method === "notifications/initialized") return new Response(null, { status: 202 });
      const name = request.params?.name ?? "";
      toolCalls.push(name);
      if (name === "projects_list" && request.params?.arguments?.includeMetadata) {
        return Response.json({ jsonrpc: "2.0", id: request.id, error: { code: -32602, message: "Unknown argument includeMetadata." } });
      }
      const result = name === "projects_list" ? { projects: [{ project: { id: "legacy", name: "Registry", slug: "legacy" } }] }
        : name === "project_inspect" ? { deployment: { id: "deployment-legacy" } }
          : name === "project_sources_read" ? { revision: 7, transfer: null, project: { id: "legacy", name: "Saved", slug: "legacy", directories: [], manifest: { version: 1, visibility: "private" }, updatedAt: 5 } } : {};
      return Response.json({ jsonrpc: "2.0", id: request.id, result: { structuredContent: { result } } });
    };
    const sources = new (await import("./project-sources")).ProjectSources("owner", "/mcp", fetcher);

    const loaded = await sources.load();

    expect(toolCalls).toEqual(["projects_list", "projects_list", "project_inspect", "project_sources_read"]);
    expect(loaded.projects[0]).toMatchObject({ id: "legacy", name: "Saved" });
    expect(loaded.deployments).toEqual({ legacy: { id: "deployment-legacy" } });
    expect(sources.revision("legacy")).toBe(7);
  });

  test("falls back when a server accepts the argument but returns the old shape", async () => {
    const toolCalls: string[] = [];
    const fetcher: typeof fetch = async (_input, init = {}) => {
      const request = JSON.parse(String(init.body)) as { id: string; method: string; params?: { name?: string } };
      if (request.method === "initialize") return Response.json({ jsonrpc: "2.0", id: request.id, result: { protocolVersion: "2025-11-25" } });
      if (request.method === "notifications/initialized") return new Response(null, { status: 202 });
      const name = request.params?.name ?? "";
      toolCalls.push(name);
      const result = name === "projects_list" ? { projects: [{ project: { id: "legacy", name: "Registry", slug: "legacy" } }] }
        : name === "project_inspect" ? { deployment: null }
          : name === "project_sources_read" ? { revision: 0, transfer: null } : {};
      return Response.json({ jsonrpc: "2.0", id: request.id, result: { structuredContent: { result } } });
    };
    const sources = new (await import("./project-sources")).ProjectSources("owner", "/mcp", fetcher);

    const loaded = await sources.load();

    expect(toolCalls).toEqual(["projects_list", "project_inspect", "project_sources_read"]);
    expect(loaded.projects).toEqual([]);
    expect(loaded.missing[0]).toMatchObject({ id: "legacy", name: "Registry" });
  });
});
