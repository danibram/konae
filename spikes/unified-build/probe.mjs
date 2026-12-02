import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { mkdtemp, mkdir, readFile, readdir, realpath, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { proposalPreviewProject } from "../../src/components/proposal-preview";
import { createDefaultManifest } from "../../src/deployments/manifest";
import { publishProject } from "../../src/deployments/release";
import { sourceBytes, sourceFilesFrom, textFiles } from "../../src/lib/source-files";
import { checkSourceFiles } from "../../src/lib/source-rules";
import initSqlJs from "sql.js";
import { createCapsuleValidator } from "../../src/agent/gate";
import { chromium } from "playwright";
import { startKernel, appFetch } from "../../tests/kernel-harness";

if (!process.argv[2]) throw Error("Pass the path to the packaged Konae CLI.");
const binary = path.resolve(process.argv[2]);
const sha = (bytes) => createHash("sha256").update(bytes).digest("hex");
const directory = await mkdtemp(path.join(tmpdir(), "konae-unified-build-"));
const reports = {};
const picture = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aPy8AAAAASUVORK5CYII=";
const handler = 'import { actions, type FunctionContext } from "konae:actions"; export function handle(_req: Request, ctx: FunctionContext<"ping">) { return new Response(actions(ctx) ? "function-ok" : "missing context"); }';
const entry = 'import "./main.css"; const view = <b>One build</b>; document.querySelector("main").textContent = view.props.children;';
const lock = {
  lockfileVersion: 3, packages: {
    "": { dependencies: { react: "19.2.7" } },
    "node_modules/react": { version: "19.2.7", resolved: "https://registry.npmjs.org/react/-/react-19.2.7.tgz", integrity: "sha512-HNe9WslTbXmFK8o8cmwgAeJFSBvt1bPdHCVKtaaV+WlAN36mpT4hcRpwbf3fY56ar2oIXzsBpOAiIRHAdY0OlQ==" },
  },
};
const project = {
  id: "unified_build", slug: "unified-build", name: "Unified build", manifest: { ...createDefaultManifest(), visibility: "public" },
  modules: { functions: { on: true } }, directories: [], encodings: { "public/pixel.png": "base64" },
  files: {
    "index.html": '<main></main><img src="./public/pixel.png">',
    "src/main.tsx": entry, "src/main.css": "main { color: teal }",
    "public/pixel.png": picture, "package.json": JSON.stringify({ dependencies: { react: "19.2.7" } }),
    "package-lock.json": JSON.stringify(lock),
    "functions.json": JSON.stringify({ version: 1, functions: { ping: { entry: "functions/ping.ts", mount: "/api/ping", methods: ["GET"], access: "anonymous" } } }),
    "functions/ping.ts": handler,
  },
};

async function agentCandidate(candidate) {
  const base = { ...candidate, files: { ...candidate.files, "src/main.tsx": "" } };
  const files = textFiles(candidate);
  const validation = await createCapsuleValidator(initSqlJs).validate(files, { state: "absent" }, { modules: candidate.modules, sourceFiles: base });
  assert.equal(validation.ok, true, JSON.stringify(validation.errors));
  const proposal = { files, changedFiles: ["src/main.tsx"], validation };
  const result = proposalPreviewProject(base, proposal);
  assert(result);
  return result;
}

async function command(argv, cwd) {
  const child = Bun.spawn(argv, { cwd, stdout: "pipe", stderr: "pipe",
    env: { PATH: process.env.PATH, NPM_CONFIG_USERCONFIG: "/dev/null", NO_COLOR: "1" } });
  const [code, stdout, stderr] = await Promise.all([child.exited, new Response(child.stdout).text(), new Response(child.stderr).text()]);
  return { code, stdout, stderr };
}

async function stage(name, candidate) {
  const root = path.join(directory, name);
  checkSourceFiles(candidate);
  for (const file of Object.keys(candidate.files)) {
    const target = path.join(root, "app", file);
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, sourceBytes(candidate, file));
  }
  await writeFile(path.join(root, "konae.json"), JSON.stringify({
    id: candidate.id, name: candidate.name, slug: candidate.slug, visibility: "public", manifest: candidate.manifest, modules: candidate.modules,
  }));
  const install = await command(["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund", "--prefer-offline"], path.join(root, "app"));
  assert.equal(install.code, 0, install.stderr);
  return root;
}

async function readTree(root, dir = "") {
  const files = [];
  for (const ent of await readdir(path.join(root, dir), { withFileTypes: true })) {
    const relative = path.posix.join(dir, ent.name);
    if (ent.isDirectory()) files.push(...await readTree(root, relative));
    else files.push([relative, await readFile(path.join(root, relative))]);
  }
  return files;
}

async function build(root) {
  return command([binary, "build", "--standard", "--dir", root], root);
}

async function artifacts(root) {
  const dist = await readTree(path.join(root, "dist"));
  const server = await readTree(path.join(root, "server"));
  const hashes = Object.fromEntries([...dist.map(([p, b]) => ["dist/" + p, sha(b)]), ...server.map(([p, b]) => ["server/" + p, sha(b)])]);
  const published = JSON.parse(await readFile(path.join(root, "server/manifest.json")));
  const bundles = Object.fromEntries(await Promise.all(Object.keys(published.hashes).map(async (name) => {
    const code = await readFile(path.join(root, "server", name + ".mjs"), "utf8");
    assert.equal(sha(code), published.hashes[name]);
    return [name, code];
  })));
  return { hashes, artifact: { ...sourceFilesFrom(dist), entrypoint: "index.html", version: 1 },
    serverArtifact: { abi: published.abi, version: 1, manifest: published.manifest, bundles } };
}

async function refused(roots, candidatePath, replacement, expected) {
  const errors = [];
  for (const root of roots) {
    const target = path.join(root, "app", candidatePath);
    const original = await readFile(target);
    try {
      await writeFile(target, replacement);
      const result = await build(root);
      assert.notEqual(result.code, 0);
      assert.match(result.stderr, expected);
      errors.push(result.stderr.replaceAll(await realpath(root), "<job>").replaceAll(root, "<job>"));
    } finally { await writeFile(target, original); }
  }
  assert.equal(errors[0], errors[1]);
}

async function checkStaticCandidate() {
  const files = { ...project.files };
  delete files["functions.json"];
  delete files["functions/ping.ts"];
  files["index.html"] = '<main></main><img src="./public/absent.png">';
  const candidate = { ...project, modules: {}, files };
  const proposal = await agentCandidate(candidate);
  const roots = await Promise.all([stage("static-editor", candidate), stage("static-agent", proposal)]);
  for (const root of roots) {
    const refused = await build(root);
    assert.notEqual(refused.code, 0);
    assert.match(refused.stderr, /absent\.png/);
    await writeFile(path.join(root, "app/index.html"), project.files["index.html"]);
    const fixed = await build(root);
    assert.equal(fixed.code, 0, fixed.stderr);
  }
  assert.deepEqual(await readTree(path.join(roots[0], "dist")), await readTree(path.join(roots[1], "dist")));
}

async function checkExport(root, hashes) {
  const exported = path.join(directory, "exported");
  const result = await command([binary, "export", "--dir", root, "--out", exported], root);
  assert.equal(result.code, 0, result.stderr);
  assert.deepEqual((await artifacts(exported)).hashes, hashes);
  const install = await command(["npm", "ci", "--ignore-scripts", "--no-audit", "--no-fund", "--prefer-offline"], path.join(exported, "app"));
  assert.equal(install.code, 0, install.stderr);
  await rm(path.join(exported, "dist"), { recursive: true });
  await rm(path.join(exported, "server"), { recursive: true });
  const rebuilt = await build(exported);
  assert.equal(rebuilt.code, 0, rebuilt.stderr);
  assert.deepEqual((await artifacts(exported)).hashes, hashes);
}

async function checkCustomBuild() {
  const custom = (root) => command([binary, "build", "--dir", root], root);
  const scripts = {
    "package.json": JSON.stringify({ scripts: { build: "node print.mjs" } }),
    "print.mjs": 'import { mkdirSync, writeFileSync } from "node:fs"; mkdirSync("dist", { recursive: true }); writeFileSync("dist/index.html", "custom output");',
    "package-lock.json": JSON.stringify({ lockfileVersion: 3, packages: { "": {} } }),
  };
  const files = { ...project.files, "build.json": JSON.stringify({ version: 1, files: Object.keys(scripts) }) };
  for (const [file, contents] of Object.entries(scripts)) files["build/" + file] = contents;
  const root = await stage("custom", { ...project, files });
  const initial = await custom(root);
  assert.equal(initial.code, 0, initial.stderr);
  assert.equal(await readFile(path.join(root, "dist/index.html"), "utf8"), "custom output");
  await writeFile(path.join(root, "dist/pixel.png"), "previous build");
  await mkdir(path.join(root, "node_modules"));
  const installed = await custom(root);
  assert.equal(installed.code, 0, installed.stderr);
  assert.equal(await readFile(path.join(root, "dist/index.html"), "utf8"), "custom output");
  const second = await stage("custom-repeat", { ...project, files });
  await mkdir(path.join(second, "node_modules"));
  const repeated = await custom(second);
  assert.equal(repeated.code, 0, repeated.stderr);
  const clean = await artifacts(second);
  const reused = await artifacts(root);
  assert("dist/pixel.png" in reused.hashes);
  assert(!("dist/pixel.png" in clean.hashes));
  await rm(path.join(root, "dist"), { recursive: true });
  await rm(path.join(root, "server"), { recursive: true });
  const cleanRebuild = await custom(root);
  assert.equal(cleanRebuild.code, 0, cleanRebuild.stderr);
  assert.deepEqual((await artifacts(root)).hashes, clean.hashes);
}

let kernel;
try {
  const roots = await Promise.all([stage("editor", project), stage("agent", await agentCandidate(project))]);
  const results = await Promise.all(roots.map(build));
  for (const result of results) assert.equal(result.code, 0, result.stderr);
  const [reviewed, agent] = await Promise.all(roots.map(artifacts));
  assert.deepEqual(reviewed.hashes, agent.hashes);
  assert.equal(reviewed.hashes["dist/pixel.png"], sha(Buffer.from(picture, "base64")));
  assert.match(reviewed.artifact.files["index.html"], /One build/);
  assert.match(reviewed.artifact.files["index.html"], /teal/);
  assert.doesNotMatch(JSON.stringify(reviewed.artifact.files), /function-ok/);
  reports.hashes = reviewed.hashes;
  await refused(roots, "index.html", '<main></main><img src="./public/absent.png">', /absent\.png/);
  await refused(roots, "functions/ping.ts", handler + '\nconst count: number = "wrong";', /TS2322/);
  for (const root of roots) assert.deepEqual((await artifacts(root)).hashes, reviewed.hashes);
  await checkStaticCandidate();
  reports.staticApp = { gateAcceptedMissingAsset: true, buildsRefused: true, fixedOutputsMatched: true };
  await checkExport(roots[0], reviewed.hashes);
  reports.exportRebuilt = true;
  await checkCustomBuild();
  reports.customBuild = { rootModulesChangedOutput: false, reusedDistKeptOldImage: true, cleanOutputsMatched: true };
  reports.refusals = ["missing asset", "Function type error"];

  const runner = path.resolve("kernel-rs/functions-runner/target/release/konae-functions-runner");
  kernel = await startKernel({ port: 24200 + Math.floor(Math.random() * 4000), data: path.join(directory, "installation"),
    setupKey: crypto.randomUUID(), ownerEmail: "build@example.test",
    env: { RUST_MIN_STACK: "16777216", KONAE_FUNCTIONS_RUNNER_KIND: "deno", KONAE_FUNCTIONS_DEVELOPMENT: "1", KONAE_FUNCTIONS_RUNNER: runner } });
  const { receipt } = await publishProject(kernel.owner, { project, confirm: async () => true,
    prepare: () => ({ sources: { files: project.files, encodings: project.encodings }, visibility: "public",
      artifact: reviewed.artifact, serverArtifact: reviewed.serverArtifact, initialModules: project.modules, observedSourcesRevision: 0 }) });
  const observed = await kernel.owner.call("project_inspect", { projectId: project.id });
  assert.equal(observed.deployment.id, receipt.id);
  for (const name of Object.keys(reviewed.artifact.files)) {
    const res = await appFetch(kernel, receipt.hostname, "/" + name);
    assert.equal(res.status, 200);
    assert.equal(sha(Buffer.from(await res.arrayBuffer())), reviewed.hashes["dist/" + name]);
  }
  const response = await appFetch(kernel, receipt.hostname, "/api/ping");
  const body = await response.text();
  assert.equal(response.status, 200, body);
  assert.equal(body, "function-ok");
  const browser = await chromium.launch({ channel: "chrome", headless: true });
  try {
    const page = await browser.newPage();
    const app = new URL(kernel.url);
    app.hostname = receipt.hostname;
    await page.goto(app.href);
    await page.waitForFunction(() => document.querySelector("main")?.textContent === "One build");
    assert.equal(await page.locator("main").evaluate(el => getComputedStyle(el).color), "rgb(0, 128, 128)");
    assert.equal(await page.locator("img").evaluate(el => el.naturalWidth), 1);
    reports.pageRendered = true;
  } finally { await browser.close(); }
  reports.deployment = { staticBytesVerified: true, functionResponse: body };
  reports.builderSha256 = sha(await readFile(binary));
  console.log(JSON.stringify(reports, null, 2));
} finally {
  await kernel?.stop();
  await rm(directory, { recursive: true, force: true });
}
