import { expect, test } from "bun:test";
import recipeCases from "../../kernel-rs/kernel/src/build-recipe-cases.json";
import { SETTINGS_FILE } from "./app-folder";
import { createProjectExport, exportedMessage } from "./export-project";
import { readAppFolder, sourcesPayload } from "./import-folder";
import { createTar, readTar } from "./tar";
import { parseFunctions, serverFolderEntries, verifyServerFolder } from "../kernel/functions";
import { encodeBase64, type Transfer } from "../mcp/client";

const settings = { id: "app_1", name: "Notes", slug: "notes", visibility: "private", signupPolicy: { mode: "closed", allowlist: [] }, signInMethods: ["password"], kernel: "0.7.0", manifest: {} };
const folder = createTar([{ path: SETTINGS_FILE, contents: JSON.stringify(settings) }, { path: "app/actions.json", contents: JSON.stringify({ version: 1, actions: {} }) }]);
const staticFolder = createTar([{ path: SETTINGS_FILE, contents: JSON.stringify(settings) }, { path: "app/index.html", contents: "<main>Home</main>" }]);
const mcp = {
  call: async <T>() => ({ manifest: { contents: [] }, downloads: {}, folder: { transferId: "folder" }, sourcesAhead: false }) as T,
  download: async (_transfer: Transfer) => folder,
  cancel: async () => ({}),
} as never;
const draft = { id: "app_1", name: "Notes", slug: "notes", files: { "index.html": "<!doctype html><img src=missing.png>" }, directories: [], manifest: { visibility: "private" }, updatedAt: 0 } as never;

test("a published app exports its folder even when the editor's draft does not build", async () => {
  let builds = 0;
  const build = async () => { builds += 1; throw Error("index.html references missing.png, but the Capsule holds no missing.png."); };
  const result = await createProjectExport(draft, "app_1", { mcp, build });
  expect(builds).toBe(0);
  const paths = readTar(new Uint8Array(await result.blob.arrayBuffer())).map((entry) => entry.path);
  expect(paths).toContain(`notes/${SETTINGS_FILE}`);
});

test("a published export projects downloaded sources and preserves published artifacts", async () => {
  const publishedSources = {
    "build.json": JSON.stringify({ version: 1, files: ["package.json", "package-lock.json", "scripts/app-build.mjs"] }),
    "build/package.json": '{"name":"published","scripts":{"build":"node scripts/app-build.mjs"}}',
    "build/package-lock.json": "{}",
    "build/scripts/app-build.mjs": 'console.log("published build");',
  };
  const releasedFunctions = parseFunctions(JSON.stringify({
    version: 1, functions: { health: { entry: "functions/health.js", mount: "/api/health", methods: ["GET"], access: "authenticated", actions: [] } },
  }));
  const bundle = '\uFEFFexport const handle = () => new Response("published");';
  const publishedSettings = {
    ...settings,
    signupPolicy: { mode: "invitation" },
    modules: { functions: { on: true }, auth: { on: true } },
    released: { actions: '{"version":1,"actions":{}}', schemaSql: "", server: { version: 1, abi: "konae-functions/1", manifest: releasedFunctions } },
  };
  const publishedFolder = createTar([
    { path: SETTINGS_FILE, contents: JSON.stringify(publishedSettings) },
    ...Object.entries(publishedSources).map(([file, contents]) => ({ path: `app/${file}`, contents })),
    { path: "app/functions.json", contents: "unfinished draft" },
    { path: "app/actions.json", contents: "unfinished draft" },
    { path: "dist/index.html", contents: "published artifact" },
    { path: "dist/deleted.bin", contents: new Uint8Array([0x89, 0xff]) },
    ...await serverFolderEntries({ version: 1, abi: "konae-functions/1", manifest: releasedFunctions, bundles: { health: bundle } }),
  ]);
  const publishedMcp = {
    ...mcp,
    call: async () => ({ manifest: { contents: [] }, downloads: {}, folder: { transferId: "folder" }, sourcesAhead: true }),
    download: async () => publishedFolder,
  } as never;
  const newerDraft = {
    ...draft,
    files: {
      ...draft.files,
      "build.json": JSON.stringify({ version: 1, files: ["package.json", "package-lock.json", "scripts/app-build.mjs"] }),
      "build/package.json": '{"name":"draft","scripts":{"build":"node scripts/app-build.mjs"}}',
      "build/package-lock.json": "draft lock",
      "build/scripts/app-build.mjs": 'console.log("draft build");',
    },
  } as never;
  let builds = 0;
  const result = await createProjectExport(newerDraft, "app_1", { mcp: publishedMcp, build: async () => { builds += 1; throw Error("published export must not build the draft"); } });
  const archive = new Uint8Array(await result.blob.arrayBuffer());
  const archiveEntries = readTar(archive);
  const paths = archiveEntries.map(entry => entry.path);
  expect(paths).toEqual([...new Set(paths)].sort());
  const entries = new Map(archiveEntries.map((entry) => [entry.path, entry.contents]));
  expect(builds).toBe(0);
  expect(new TextDecoder().decode(entries.get("notes/package.json"))).toBe(publishedSources["build/package.json"]);
  expect(new TextDecoder().decode(entries.get("notes/scripts/app-build.mjs"))).toBe(publishedSources["build/scripts/app-build.mjs"]);
  expect(new TextDecoder().decode(entries.get("notes/dist/index.html"))).toBe("published artifact");
  expect(entries.get("notes/server/health.mjs")).toEqual(new TextEncoder().encode(bundle));
  expect(entries.get("notes/dist/deleted.bin")).toEqual(new Uint8Array([0x89, 0xff]));
  expect(entries.has("notes/app/deleted.bin")).toBe(false);
  expect(new TextDecoder().decode(entries.get("notes/app/functions.json"))).toBe("unfinished draft");
  expect(new TextDecoder().decode(entries.get("notes/compose.yaml"))).toContain("KONAE_FUNCTIONS_RUNNER_KIND");
  expect(result.sourcesAhead).toBe(true);
  const imported = readAppFolder(archive);
  await verifyServerFolder(imported.server ?? {});
  expect(imported.settings).toEqual(publishedSettings);
  const payload = sourcesPayload(imported, { id: "app_2", name: "Restored", slug: "restored" }, "private");
  expect(payload.initialReleased).toEqual(publishedSettings.released);
  expect(payload.serverArtifact?.manifest.functions.health.access).toBe("authenticated");
  expect(payload.serverArtifact?.bundles.health).toBe(bundle);
});

test("a published static app exports without actions.json", async () => {
  const staticMcp = {
    ...mcp,
    download: async (_transfer: Transfer) => staticFolder,
  } as never;
  const result = await createProjectExport(draft, "app_1", { mcp: staticMcp, build: async () => { throw Error("the draft is not built"); } });
  const paths = readTar(new Uint8Array(await result.blob.arrayBuffer())).map((entry) => entry.path);
  expect(paths).toContain("notes/app/index.html");
  expect(paths).not.toContain("notes/app/actions.json");
});

test("a broken draft recipe does not block exporting and importing the published page", async () => {
  const released = { actions: '{"version":1,"actions":{}}', schemaSql: "" };
  const projectFiles = { "build.json": '{"version":1,"files":["package.json","package-lock.json"]}', "index.html": "<p>Draft</p>" };
  await expect(createProjectExport({ ...draft, files: projectFiles })).rejects.toThrow("missing or invalid source");
  const archive = createTar([
    { path: SETTINGS_FILE, contents: JSON.stringify({ ...settings, released }) },
    ...Object.entries(projectFiles).map(([path, contents]) => ({ path: `app/${path}`, contents })),
    { path: "dist/index.html", contents: "<p>Published</p>" },
  ]);
  const publishedMcp = { ...mcp, download: async () => archive } as never;
  const exported = await createProjectExport(draft, "app_1", { mcp: publishedMcp, build: async () => { throw Error("unexpected build"); } });
  const imported = readAppFolder(new Uint8Array(await exported.blob.arrayBuffer()));
  const payload = sourcesPayload(imported, { id: "app_2", name: "Restored", slug: "restored" }, "private");
  expect(payload.initialReleased).toEqual(released);
  expect(payload.artifact.files["index.html"]).toBe("<p>Published</p>");
  expect(payload.project.files).toEqual(projectFiles);
});

test("a published function app export selects the StarlingMonkey runner in Compose", async () => {
  const functionFolder = createTar([
    { path: SETTINGS_FILE, contents: JSON.stringify(settings) },
    { path: "app/actions.json", contents: JSON.stringify({ version: 1, actions: {} }) },
    { path: "app/functions.json", contents: JSON.stringify({ version: 1, functions: { hello: { entry: "functions/hello.js", methods: ["GET"], mount: "/api/hello", access: "anonymous", actions: [] } } }) },
    { path: "dist/index.html", contents: "published artifact" },
    { path: "server/manifest.json", contents: "{}" },
  ]);
  const functionMcp = { ...mcp, download: async (_transfer: Transfer) => functionFolder } as never;
  const result = await createProjectExport(draft, "app_1", { mcp: functionMcp, build: async () => { throw Error("published export must not build the draft"); } });
  const compose = readTar(new Uint8Array(await result.blob.arrayBuffer())).find((entry) => entry.path === "notes/compose.yaml")!;
  expect(new TextDecoder().decode(compose.contents)).toContain("KONAE_FUNCTIONS_RUNNER_KIND: ${KONAE_FUNCTIONS_RUNNER_KIND:-wasm}");
});

test("a custom draft exports its recipe and sources for a local build", async () => {
  const project = { ...draft, files: { ...draft.files, ...recipeCases[0].files } };
  const result = await createProjectExport(project, undefined, { mcp, build: async () => { throw Error("unexpected standard build"); } });
  const paths = readTar(new Uint8Array(await result.blob.arrayBuffer())).map(({ path }) => path);
  expect(paths).toContain("notes/app/build.json");
  expect(paths).toContain("notes/package-lock.json");
  expect(paths.some(path => path.startsWith("notes/dist/") || path.startsWith("notes/server/"))).toBe(false);
  expect(exportedMessage(result.filename, false, false, result.sourcesOnly)).toContain("`npm ci` and then `konae build`");
});

test("a draft is built for its export, and a draft that does not build says why", async () => {
  const build = async () => { throw Error("index.html references missing.png, but the Capsule holds no missing.png."); };
  await expect(createProjectExport(draft, undefined, { mcp, build })).rejects.toThrow("missing.png");
});

test("a draft's export writes a file that is not text as its bytes", async () => {
  const png = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0, 0xff]);
  const withLogo = { id: "app_1", name: "Notes", slug: "notes", files: { "index.html": "<main></main>", "actions.json": JSON.stringify({ version: 1, actions: {} }), "public/logo.png": encodeBase64(png) }, encodings: { "public/logo.png": "base64" }, directories: ["public"], manifest: { visibility: "private" }, updatedAt: 0 } as never;
  const build = async () => ({ version: 1, entrypoint: "index.html", files: { "index.html": "<main></main>", "logo.png": encodeBase64(png) }, encodings: { "logo.png": "base64" } }) as never;
  const result = await createProjectExport(withLogo, undefined, { mcp, build });
  const entries = new Map(readTar(new Uint8Array(await result.blob.arrayBuffer())).map((entry) => [entry.path, entry.contents]));
  expect(entries.get("notes/app/public/logo.png")).toEqual(png);
  expect(entries.get("notes/dist/logo.png")).toEqual(png);
  expect(new TextDecoder().decode(entries.get("notes/scripts/babel-parser.cjs"))).toContain("parseExpression");
  expect(new TextDecoder().decode(entries.get("notes/scripts/BABEL-PARSER-LICENSE"))).toContain("Permission is hereby granted");
});

test("a draft export writes only module states the owner or template chose", async () => {
  const withActions = { ...draft, modules: { seo: { on: true, canonical: "path", image: "social.png" } }, files: { ...draft.files, "actions.json": JSON.stringify({ version: 1, actions: {} }) } } as never;
  const result = await createProjectExport(withActions, undefined, {
    mcp,
    build: async () => ({ version: 1, entrypoint: "index.html", files: { "index.html": "<main></main>" } }) as never,
  });
  const entry = readTar(new Uint8Array(await result.blob.arrayBuffer())).find((item) => item.path === `notes/${SETTINGS_FILE}`)!;
  const exported = JSON.parse(new TextDecoder().decode(entry.contents));
  expect(Object.keys(exported.modules).sort()).toEqual(["seo"]);
  expect(exported.modules.seo).toEqual({ on: true, canonical: "path", image: "social.png" });
});

test("a draft export carries schema transform definitions in app/ and omits them from dist/", async () => {
  const source = '{"version":1,"transitions":[]}';
  const withTransforms = { ...draft, files: { ...draft.files, "actions.json": JSON.stringify({ version: 1, actions: {} }), "schema-transforms.json": source } } as never;
  const result = await createProjectExport(withTransforms, undefined, {
    mcp,
    build: async () => ({ version: 1, entrypoint: "index.html", files: { "index.html": "<main></main>" } }) as never,
  });
  const paths = readTar(new Uint8Array(await result.blob.arrayBuffer())).map((entry) => entry.path);
  expect(paths).toContain("notes/app/schema-transforms.json");
  expect(paths).not.toContain("notes/dist/schema-transforms.json");
});

test("import rejects repeated paths before reading their contents", () => {
  for (const path of ["konae.json", "app/build.json", "app/empty.txt", "dist/index.html", "server/manifest.json", "data/files/index.json", "package.json"]) {
    const entries = [{ path: "konae.json", contents: JSON.stringify(settings) }];
    if (path !== "konae.json") entries.push({ path, contents: "" });
    entries.push({ path, contents: "second entry" });
    expect(() => readAppFolder(createTar(entries))).toThrow(`Duplicate app folder path ${JSON.stringify(path)}`);
  }
});

test("an older export regenerates repeated projections from app/build in either order", async () => {
  const sources = recipeCases[0].files;
  if (!sources) throw new Error("Missing custom build fixture");
  const collisions = [{ path: "package.json", contents: sources["build/package.json"]! }, { path: "package.json", contents: "{}" }];
  for (const roots of [collisions, [...collisions].reverse()]) {
    const archive = createTar([
      { path: "konae.json", contents: JSON.stringify(settings) },
      ...roots,
      ...Object.entries(sources).map(([file, contents]) => ({ path: `app/${file}`, contents })),
    ]);
    expect(readAppFolder(archive).sources.files).toEqual(sources);
    const legacyMcp = { ...mcp, download: async () => archive } as never;
    const exported = await createProjectExport(draft, "app_1", { mcp: legacyMcp, build: async () => { throw Error("unexpected build"); } });
    const output = readTar(new Uint8Array(await exported.blob.arrayBuffer())).filter(entry => entry.path === "notes/package.json");
    expect(output.map(entry => new TextDecoder().decode(entry.contents))).toEqual([sources["build/package.json"]]);
  }
});

test("import rejects competing wrappers and declared directories that collide with files", () => {
  const contents = JSON.stringify(settings);
  expect(() => readAppFolder(createTar([
    { path: "first/konae.json", contents }, { path: "second/konae.json", contents },
  ]))).toThrow("Multiple app folders contain konae.json.");
  expect(() => readAppFolder(createTar([
    { path: "konae.json", contents: JSON.stringify({ ...settings, directories: ["assets/empty"] }) },
    { path: "app/assets", contents: "" },
  ]))).toThrow('App folder path "app/assets" is both a file and a directory.');
});
