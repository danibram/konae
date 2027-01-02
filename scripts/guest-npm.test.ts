import { afterEach, expect, spyOn, test } from "bun:test";
import dns from "node:dns/promises";
import { mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { editGuestDependencies, needsNodeForHooks, offlineInstallScript, prepareNpmCache } from "./guest-npm";
import type { GuestRun } from "./guest-exec";
import type { GuestDependencyRoot } from "./guest-build-job";

const pkg = "picocolors";
const integrity = "sha512-xceH2snhtb5M9liqDsmEw56le376mTZkEX/jEb/RxNFyegNul7eNslCXP9FDj/Lcu0X8KEyMceP2ntpaHrDEVA==";
const entry = { version: "1.1.1", resolved: "https://registry.npmjs.org/picocolors/-/picocolors-1.1.1.tgz", integrity };
const manifest = JSON.stringify({ dependencies: { [pkg]: "1.1.1" } });
const lock = (overrides = {}) => JSON.stringify({
  lockfileVersion: 3, packages: { "": JSON.parse(manifest), ["node_modules/" + pkg]: {...entry,...overrides } } });
const app: GuestDependencyRoot = { dir: "app", manifest, lock: lock() };
const recipe: GuestDependencyRoot = { ...app, dir: "." };
const signal = new AbortController().signal;
const toolchain = { distro: "linux", bun: Buffer.from("bun"), tools: Buffer.from("tools"), toolchainDigest: "test-digest" };
const temporary: string[] = [];
async function options(roots: GuestDependencyRoot[] = [app]) {
  const cacheDir = await mkdtemp(path.join(tmpdir(), "konae-guest-npm-"));
  temporary.push(cacheDir);
  return { roots, cacheDir, offline: false, signal, toolchain, runGuest: async (_run: GuestRun): Promise<Uint8Array> => {
    throw Error("Unexpected guest request.");
  } };
}

afterEach(async () => { await Promise.all(temporary.splice(0).map(dir => rm(dir, { recursive: true, force: true }))); });

test("validates the manifest and every lock entry before admitting a guest or using its cache", async () => {
  const config = await options();
  const invalid = [
    { ...app, manifest: "[]" }, { ...app, lock: undefined },
    { ...app, lock: JSON.stringify({ ...JSON.parse(lock()), lockfileVersion: 2, dependencies: { [pkg]: { ...entry, resolved: "file:local" } } }) },
    { ...app, manifest: '{"workspaces":[]}' }, { ...app, manifest: '{"overrides":{"picocolors":"file:vendor"}}' },
    ...["file:vendor", "vendor.tgz", "workspace:*", "git+https://example.test/lib", "https://example.test/lib.tgz", "org/repo", ">=1 || file:vendor"].map(spec => (
      { ...app, manifest: JSON.stringify({ devDependencies: { color: spec } }) }
    )),
    ...[{ resolved: "https://example.test/archive.tgz" }, { resolved: "https://registry.npmjs.org:444/a.tgz" },
      { resolved: "http://registry.npmjs.org/a.tgz" }, { link: true }, { integrity: "" }, { integrity: "sha512-YQ==" },
      { version: "^1.0.0" }, { dependencies: { helper: "file:helper" } }].map(fields => ({...app, lock: lock(fields) }))];
  for (const root of invalid) {
    await expect(prepareNpmCache({ ...config, roots: [root] })).rejects.toThrow(/package(-lock)?\.json/);
    expect(() => offlineInstallScript([root])).toThrow();
  }
  expect(() => offlineInstallScript([app, app])).toThrow("Duplicate");
});

test("accepts a dependency range that also names a release tag", () => {
  const range = ">=3.0.0 || insiders || >=4.0.0-alpha.20";
  expect(() => offlineInstallScript([{ ...app, lock: lock({ peerDependencies: { tailwindcss: range } }) }])).not.toThrow();
});

test("a static root skips npm and dependency-free lifecycle hooks run offline", async () => {
  const blank = { dir: "." as const, manifest: "{}" };
  const hooks = { dir: "app" as const, manifest: '{"scripts":{"prepare":"node prepare.cjs"}}' };
  expect(await prepareNpmCache(await options([blank, hooks]))).toBeUndefined();
  expect(offlineInstallScript([blank])).toBe("");
  expect(needsNodeForHooks([blank, app])).toBe(false);
  expect(needsNodeForHooks([hooks])).toBe(true);
  expect(offlineInstallScript([hooks])).toContain("npm run --offline --ignore-scripts prepare");
});

test("the registry guest receives only install metadata and never runs package scripts", async () => {
  const root = {
    ...app, lock: lock({ hasInstallScript: true }),
    manifest: JSON.stringify({ ...JSON.parse(manifest), trustedDependencies: ["other"], scripts: { postinstall: "node hook.js" } }),
  };
  expect(needsNodeForHooks([{ ...app, lock: root.lock }])).toBe(true);
  const config = await options([root]);
  await prepareNpmCache({ ...config, runGuest: async request => {
    expect(JSON.parse(new TextDecoder().decode(request.inputs["app.json"]))).toEqual({
      dependencies: { [pkg]: "1.1.1" }, trustedDependencies: [pkg],
    });
    expect(request.command).toContain("--ignore-scripts");
    expect(request.command).toContain("--backend=hardlink");
    expect(request.command).not.toContain("npm run");
    return Buffer.from("archive");
  } });
  const offline = offlineInstallScript([root]);
  expect(offline).toMatch(/bun install --frozen-lockfile.*--backend=hardlink.*--offline/);
  expect(offline.indexOf("npm run")).toBeGreaterThan(offline.indexOf("node_modules"));
});

test("a cold cache mounts only the two roots' manifests, locks and Bun and scopes each connection to npm", async () => {
  const config = await options([recipe, app]);
  const archive = Buffer.from("complete guest archive");
  const cached = await prepareNpmCache({ ...config, runGuest: async request => {
    expect(Object.keys(request.inputs).sort()).toEqual(["app-lock.json", "app.json", "recipe-lock.json", "recipe.json"]);
    expect(request.bun).toBe(toolchain.bun);
    expect(request.command.match(/bun pm migrate/g)).toHaveLength(2);
    expect(request.command.match(/bun install --frozen-lockfile.*--ignore-scripts/g)).toHaveLength(2);
    expect(request.command).not.toContain("npm ci");
    expect(request.capture).toBe("/tmp/cache.tar.gz");
    expect(await request.net!.lookup("example.test")).toEqual([]);
    const events = { onConnect() {}, onData() {}, onDrain() {}, onEnd() {}, onClose() {} };
    expect(() => request.net!.connect({ host: "registry.npmjs.org", port: 80 }, events)).toThrow("443");
    expect(() => request.net!.connect({ host: "example.test", port: 443 }, events)).toThrow("443");
    expect(request.net!.udp).toBeUndefined();
    return archive;
  } });
  expect(cached).toEqual(archive);
  const offline = { ...config, offline: true };
  expect(await prepareNpmCache({ ...offline, roots: [app, recipe] })).toEqual(archive);
  await expect(prepareNpmCache({ ...offline, roots: [app] })).rejects.toThrow("picocolors");
  await expect(prepareNpmCache({ ...offline, roots: [{ ...recipe, lock: recipe.lock + "\n" }, app] })).rejects.toThrow("Offline");
  await expect(prepareNpmCache({ ...offline, toolchain: { ...toolchain, toolchainDigest: "next" } })).rejects.toThrow("Offline");
  const [file] = await readdir(config.cacheDir);
  await writeFile(path.join(config.cacheDir, file), "incomplete");
  await expect(prepareNpmCache(offline)).rejects.toThrow("Offline");
});

test("the registry must resolve to public IPv4 addresses before npm can connect", async () => {
  const config = await options();
  const lookup = spyOn(dns, "resolve4").mockResolvedValue(["104.16.0.34", "192.0.2.1"]);
  try {
    await expect(prepareNpmCache({ ...config, runGuest: async job => {
      await job.net!.lookup("registry.npmjs.org");
      throw Error("Unexpected registry approval.");
    } })).rejects.toThrow("public IPv4");
    expect(await readdir(config.cacheDir)).toEqual([]);
  } finally { lookup.mockRestore(); } });

test("a failed or cancelled fill leaves no cache and overlapping fills publish a complete archive", async () => {
  const config = await options();
  const controller = new AbortController();
  await expect(prepareNpmCache({ ...config, signal: controller.signal, runGuest: async () => {
    controller.abort();
    return Buffer.from("cancelled");
  } })).rejects.toThrow();
  await expect(prepareNpmCache(config)).rejects.toThrow("Unexpected guest request");
  expect(await readdir(config.cacheDir)).toEqual([]);
  const archives = [Buffer.alloc(50000, 1), Buffer.alloc(80000, 2)];
  await Promise.all(archives.map(archive => prepareNpmCache({ ...config, runGuest: async () => archive })));
  const bytes = await prepareNpmCache({ ...config, offline: true });
  expect(archives.some(archive => archive.equals(bytes!))).toBe(true);
  expect(await readdir(config.cacheDir)).toHaveLength(1);
});

test("editing a legacy root accepts only an exact version and verifies both captured files", async () => {
  const config = await options([app, { ...recipe, lock: undefined }]);
  const edit = { root: "app/build" as const, package: pkg, version: "1.1.1" };
  const request = { ...config, edit };
  for (const bad of [{ package: "./local" }, { package: "two packages" }, { version: "latest" }, { version: "~1.1.1" }]) {
    await expect(editGuestDependencies({ ...request, edit: { ...edit, ...bad } })).rejects.toThrow("exact version");
  }
  const edited = { manifest, lock: lock() };
  expect(await editGuestDependencies({ ...request, runGuest: async job => {
    expect(Object.keys(job.inputs).sort()).toEqual(["edit.txt", "recipe.json", "tools.tgz"]);
    expect(job.command).not.toContain(pkg);
    expect(job.inputs["edit.txt"].toString()).toBe(pkg + "@1.1.1");
    return Buffer.from(JSON.stringify(edited));
  } })).toEqual(edited);
  await expect(editGuestDependencies({ ...request, runGuest: async () => Buffer.from(JSON.stringify({ manifest: "{}", lock: lock() })) }))
    .rejects.toThrow("both files");
});

const distro = process.env.KONAE_TEST_NPM_DISTRO;
const toolsPath = process.env.KONAE_TEST_NPM_TOOLS;
const bunPath = process.env.KONAE_TEST_BUN;
test.skipIf(!distro || !toolsPath)("real guests edit npm, fill two locks, install offline and run lifecycle hooks", async () => {
  const { runGuest } = await import("./guest-exec");
  const config = await options([]);
  const tools = await readFile(toolsPath!);
  const npm = { distro: distro!, tools, toolchainDigest: toolchain.toolchainDigest };
  const edited = await editGuestDependencies({ ...config, runGuest, toolchain: npm, edit: { root: "app", package: pkg, version: "1.0.0" } });
  Bun.gc(true);
  const bun = bunPath ? await readFile(bunPath) : (await (await import("./guest-toolchain")).loadToolchain({ profile: "bun", offline: true, signal })).bun!;
  const common = { ...config, runGuest, toolchain: { ...npm, bun } };
  const hooks = { preinstall: "node hook.cjs preinstall", postinstall: "node hook.cjs postinstall", prepare: "node hook.cjs prepare" };
  const roots = [{ ...recipe, manifest: JSON.stringify({ ...JSON.parse(recipe.manifest), scripts: hooks }) }, { dir: "app" as const, ...edited }];
  const archive = await prepareNpmCache({ ...common, roots });
  expect(archive!.byteLength).toBeGreaterThan(100);
  expect(await prepareNpmCache({ ...common, roots, offline: true, runGuest: config.runGuest })).toEqual(archive);
  const wrongHash = "sha512-" + Buffer.alloc(64).toString("base64");
  await expect(prepareNpmCache({ ...common, roots: [{ ...recipe, lock: lock({ integrity: wrongHash }) }] })).rejects.toThrow();
  const mismatched = { ...recipe, manifest: edited.manifest };
  await expect(prepareNpmCache({ ...common, roots: [mismatched] })).rejects.toThrow();
  expect(await readdir(config.cacheDir)).toHaveLength(1);
  Bun.gc(true);
  const noDeps = { dir: "." as const, manifest: JSON.stringify({ scripts: hooks }) };
  const result = await runGuest({ distro: distro!, bun, signal, inputs: {
    "tools.tgz": tools, "cache.tar.gz": archive!, "recipe.json": Buffer.from(roots[0].manifest), "recipe-lock.json": Buffer.from(recipe.lock!),
    "app.json": Buffer.from(edited.manifest), "app-lock.json": Buffer.from(edited.lock), "hooks.json": Buffer.from(noDeps.manifest),
    "hook.cjs": Buffer.from('require("fs").appendFileSync("order",process.argv[2]+"\\n")'),
  }, command: `
    mkdir -p /tmp/npm-test-work
    cd /tmp/npm-test-work
    test ! -e /sys/class/net/eth0
    mkdir app
    tar xzf /inputs/cache.tar.gz -C /tmp/npm-cache
    cp /inputs/hooks.json package.json
    cp /inputs/hook.cjs .
    ${offlineInstallScript([noDeps])}
    mv order hooks-without-deps
    cp /inputs/recipe.json package.json
    cp /inputs/recipe-lock.json package-lock.json
    cp /inputs/app.json app/package.json
    cp /inputs/app-lock.json app/package-lock.json
    ${offlineInstallScript(roots)}
    cmp order hooks-without-deps
    node -e "for (const root of ['.', './app']) console.log(require(root + '/node_modules/picocolors/package.json').version)" > /tmp/result.txt
    cat order >> /tmp/result.txt
  `, capture: "/tmp/result.txt" });
  expect(Buffer.from(result!).toString()).toBe("1.1.1\n1.0.0\npreinstall\npostinstall\nprepare\n");
}, 360000);
