import assert from "node:assert/strict";
import { mkdir, mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { buildLocal } from "../../scripts/konae";
import { proposalPreviewProject } from "../../src/components/proposal-preview";
import { createProjectExport } from "../../src/lib/export-project";
import { buildProjectInBrowser } from "../../src/runtime/browser-build";
import { readTar } from "../../src/lib/tar";

const root = await mkdtemp(path.join(tmpdir(), "konae-recipe-probe-"));
const script = `
import fs from 'node:fs';
fs.mkdirSync('dist', { recursive: true });
fs.mkdirSync('server', { recursive: true });
fs.writeFileSync('dist/index.html', '<p>custom-page</p>');
fs.writeFileSync('server/ping.mjs', 'export function handle(){return new Response("custom-server")}');
`;
const files = {
  "app.js": "document.title='fixture'",
  "public/old.txt": "old",
  "functions.json": JSON.stringify({ version: 1, functions: { ping: {
    entry: "functions/ping.js", mount: "/api/ping", methods: ["GET"], access: "anonymous"
  } } }),
  "functions/ping.js": 'export function handle(){return new Response("source-server")}',
  "build.json": JSON.stringify({ version: 1, files: ["package.json", "package-lock.json", "make.mjs"] }),
  "build/package.json": JSON.stringify({ name: "fixture", scripts: { build: "node make.mjs" } }),
  "build/package-lock.json": JSON.stringify({ lockfileVersion: 3, packages: { "": {} } }),
  "build/make.mjs": script
};
const project = { id: "fixture", name: "Fixture", slug: "fixture", manifest: { visibility: "public" },
  modules: { functions: { on: true } }, directories: [], files };
const proposalFiles = { ...files };
delete proposalFiles["public/old.txt"];
const deleted = "public/old.txt";
const preview = proposalPreviewProject(project, {
  files: proposalFiles, changedFiles: [deleted], validation: { ok: true, errors: [], checked: [] }
});
assert.ok(preview && !(deleted in preview.files));
try {
  const page = { ...project, modules: {}, files: { "index.html": '<img src="./public/old.txt">', [deleted]: "old" } };
  const pageProposal = { files: { "index.html": page.files["index.html"] }, changedFiles: [deleted],
    validation: { ok: true, errors: [], checked: [] } };
  const reviewedPage = proposalPreviewProject(page, pageProposal);
  await assert.rejects(buildProjectInBrowser(reviewedPage), /no public\/old\.txt/);
  const overlay = await buildProjectInBrowser({ ...page, files: { ...page.files, ...pageProposal.files } });
  assert.equal(overlay.files[deleted], "old");
  const exported = await createProjectExport(preview);
  const entries = readTar(new Uint8Array(await exported.blob.arrayBuffer()));
  const packages = entries.filter(entry => entry.path === "fixture/package.json");
  assert.equal(packages.length, 2);
  assert.notDeepEqual(packages[0].contents, packages[1].contents);
  assert.ok(!entries.some(entry => entry.path === "fixture/app/" + deleted));
  for (const entry of entries) {
    const target = path.join(root, path.relative("fixture", entry.path));
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, entry.contents);
  }
  await buildLocal(root);
  assert.equal(await readFile(path.join(root, "dist/index.html"), "utf8"), "<p>custom-page</p>");
  assert.match(await readFile(path.join(root, "server/ping.mjs"), "utf8"), /source-server/);
  await rm(path.join(root, "app/build.json"));
  await rm(path.join(root, "app/build"), { recursive: true });
  const put = async (name, value) => {
    const target = path.join(root, "app", name);
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, value);
  };
  await put("package.json", JSON.stringify({ dependencies: { "probe-package": "1.0.0" } }));
  await put("node_modules/probe-package/package.json", JSON.stringify({
    name: "probe-package", version: "1.0.0", exports: { "./label": { browser: "./browser.js", default: "./default.js" } }
  }));
  await put("node_modules/probe-package/browser.js", 'export default "browser-export"');
  await put("node_modules/probe-package/default.js", 'export default "default-export"');
  await put("shared.js", 'export const value = "shared-one"');
  await put("app.js", 'import {value} from "./shared.js"; document.title=value;');
  const functions = JSON.parse(files["functions.json"]);
  functions.functions.other = { ...functions.functions.ping, mount: "/api/other", entry: "functions/other.js" };
  await put("functions.json", JSON.stringify(functions));
  await put("functions/ping.js", 'import {value} from "../shared.js"; export const handle=()=>new Response(value)');
  await put("functions/other.js", 'import label from "probe-package/label"; export const handle=()=>new Response(label)');
  const standard = async () => {
    await buildLocal(root, { recipe: "standard" });
    return Promise.all(["dist/index.html", "server/ping.mjs", "server/other.mjs"].map(name => readFile(path.join(root, name), "utf8")));
  };
  const initial = await standard();
  await put("shared.js", 'export const value = "shared-two"');
  const changed = await standard();
  assert.match(changed[0], /shared-two/);
  assert.match(changed[1], /shared-two/);
  assert.notEqual(changed[0], initial[0]);
  assert.notEqual(changed[1], initial[1]);
  assert.equal(changed[2], initial[2]);
  assert.match(changed[2], /browser-export/);
  console.log(JSON.stringify({ customDraftRootManifests: packages.length, removedSourceInExport: false, oldTextInOverlay: true,
    sharedEditChanged: ["dist/index.html", "server/ping.mjs"], unchangedSubpath: "server/other.mjs",
    dist: "custom-page", server: "source-server", scriptServerSurvived: false }));
} finally {
  await rm(root, { recursive: true, force: true });
}
