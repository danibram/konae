import { expect, test } from "bun:test";
import { execFileSync, spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs";
import os from "node:os";
import path from "node:path";
import { defaultModuleStates, generatedBuildScript, generatedFiles, type AppSettings } from "./app-folder";

test("module defaults preserve only module choices that already exist", () => {
  expect(defaultModuleStates()).toEqual({});
  expect(defaultModuleStates({ seo: { on: true, canonical: "path", image: "social.png" }, actions: { on: false }, http: { on: false }, calls: { on: false } })).toEqual({
    actions: { on: false }, calls: { on: false }, http: { on: false }, seo: { on: true, canonical: "path", image: "social.png" } });
  expect(defaultModuleStates({ files: { on: true } })).toEqual({ files: { on: true, fileAccess: null } });
  const declared = { documents: { on: true }, mcp: { on: true }, "file-intake": { on: false } };
  expect(defaultModuleStates(declared)).toEqual(declared);
});

const settings: AppSettings = {
  id: "notes-1", name: "Notes", slug: "notes", visibility: "private",
  signupPolicy: { mode: "invitation" }, signInMethods: ["password"], kernel: "0.1.0", manifest: { version: 1, routing: "pages" } };
const repo = path.resolve(import.meta.dir, "../..");
const parserSource = readFileSync(path.join(repo, "node_modules/@babel/parser/lib/index.js"), "utf8");
const parserLicense = readFileSync(path.join(repo, "node_modules/@babel/parser/LICENSE"), "utf8");
const generated = (input: Omit<Parameters<typeof generatedFiles>[0], "parserSource" | "parserLicense" | "typecheckApp" | "nodeCompat" | "nodeCompatProviders">) => generatedFiles({ ...input, typecheckApp: readFileSync(path.join(repo, "src/lib/typecheck-app.mjs"), "utf8"), nodeCompat: readFileSync(path.join(repo, "src/lib/node-compat.js"), "utf8"), nodeCompatProviders: readFileSync(path.join(repo, "src/lib/node-compat-providers.js"), "utf8"), parserSource, parserLicense });
const folderSettings = (hasFunctions = false) => generated({ settings, actionsSource: `{"version":1,"actions":{}}`, schemaSource: "", functionsSource: hasFunctions ? JSON.stringify({ version: 1, functions: { hello: { entry: "functions/hello.js", methods: ["GET"], mount: "/api/hello", access: "anonymous", actions: [] } } }) : undefined, runtime: "", staticArtifact: "", localBuilder: "", hasFunctions });

test("the app folder's AGENTS.md tells a person or agent to escape text written into the page", () => {
  const files = generated({ settings, actionsSource: `{"version":1,"actions":{}}`, schemaSource: "", runtime: "", staticArtifact: "", localBuilder: "" });
  const guide = files.find((file) => file.path === "AGENTS.md")?.contents as string;
  expect(guide).toContain("`textContent` or the template's `escapeHtml`, in attributes too");
  expect(guide).toContain("StarlingMonkey is the default production runner.");
  expect(guide).toContain("may draw its own access pages in `app/pages/auth/sign-in.html`, `invitation.html` and `password.html`");
  expect(guide).toContain("Read `platform_guide` topic `sdk` for each call and a complete sign-in page.");
  expect(guide).toContain("Set `KONAE_MAIL_TRANSPORT` to `resend`, `smtp` or `development`.");
  expect(guide).toContain("`KONAE_MAIL_SECRET` to at least 32 characters.");
});

test("the folder's .env.example names the image of the Kernel version its konae.json carries", () => {
  const entries = (kernel: string) => generated({ settings: { ...settings, kernel }, actionsSource: `{"version":1,"actions":{}}`, schemaSource: "", runtime: "", staticArtifact: "", localBuilder: "" });
  const env = (kernel: string) => entries(kernel).find((file) => file.path === ".env.example")?.contents as string;
  expect(env("0.6.0").split("\n")[0]).toBe("KONAE_KERNEL_IMAGE=ghcr.io/danibram/konae-kernel:0.6.0");
  expect(env("0.7.1").split("\n")[0]).toBe("KONAE_KERNEL_IMAGE=ghcr.io/danibram/konae-kernel:0.7.1");
  expect(entries("0.6.0").find((file) => file.path === "AGENTS.md")?.contents).toContain("Releases publish that tag for linux/amd64 and linux/arm64.");
  const compose = entries("0.6.0").find((file) => file.path === "compose.yaml")?.contents as string;
  expect(compose).toContain("${KONAE_KERNEL_IMAGE:?");
});

test("the folder guide names the required call secrets once", () => {
  const call = { kind: "call", access: "authenticated", method: "POST", url: "https://inbox.example.org/events", bindings: [] };
  const actionsSource = JSON.stringify({ version: 1, actions: {
    "inbox.first": {...call, auth: { key: "inbox_key" } }, "inbox.second": {...call, auth: { key: "inbox_key" } } } });
  const files = generated({ settings, actionsSource, schemaSource: "", runtime: "", staticArtifact: "", localBuilder: "" });
  const guide = files.find((file) => file.path === "AGENTS.md")?.contents;
  expect(guide).toContain("The app's routes and calls require the secret inbox_key.");
});

test("the generated compose stays unchanged when the published app has no functions", () => {
  const files = folderSettings();
  const compose = files.find((file) => file.path === "compose.yaml")?.contents as string;
  const env = files.find((file) => file.path === ".env.example")?.contents as string;
  expect(compose).not.toContain("KONAE_FUNCTIONS_RUNNER");
  expect(compose).not.toContain("cgroup:");
  expect(compose).not.toContain("cap_add:");
  expect(compose).not.toContain("/sys/fs/cgroup");
  expect(env).not.toContain("KONAE_FUNCTIONS_");
});

test("the generated compose configures the packaged Wasm runner and persistent cache for published functions", () => {
  const files = folderSettings(true);
  const compose = files.find((file) => file.path === "compose.yaml")?.contents as string;
  const env = files.find((file) => file.path === ".env.example")?.contents as string;
  expect(compose).toContain("KONAE_FUNCTIONS_RUNNER: ${KONAE_FUNCTIONS_RUNNER:-/usr/local/lib/konae/functions-runner-wasm}");
  expect(compose).toContain("KONAE_FUNCTIONS_RUNNER_KIND: ${KONAE_FUNCTIONS_RUNNER_KIND:-wasm}");
  expect(compose).toContain("KONAE_FUNCTIONS_PREPARER: ${KONAE_FUNCTIONS_PREPARER:-/usr/local/lib/konae/functions-prepare}");
  expect(compose).toContain("KONAE_FUNCTIONS_WASM_CACHE: ${KONAE_FUNCTIONS_WASM_CACHE:-/kernel/.konae/wasm-cache}");
  expect(compose).toContain('KONAE_FUNCTIONS_UID: ${KONAE_FUNCTIONS_UID:-10002}');
  expect(compose).toContain('KONAE_FUNCTIONS_GID: ${KONAE_FUNCTIONS_GID:-10002}');
  expect(compose).not.toContain("cgroup:");
  expect(compose).toContain("- SETUID\n      - SETGID\n      - KILL");
  expect(compose).not.toContain("SYS_ADMIN");
  expect(compose).not.toContain("security_opt:");
  expect(compose).not.toContain("cgroup_parent");
  expect(compose).not.toContain("/sys/fs/cgroup");
  expect(compose.match(/volumes:/g)).toHaveLength(2);
  expect(env).toContain("KONAE_FUNCTIONS_RUNNER_KIND=wasm");
  expect(env).toContain("KONAE_FUNCTIONS_RUNNER=/usr/local/lib/konae/functions-runner-wasm");
  expect(env).toContain("KONAE_FUNCTIONS_PREPARER=/usr/local/lib/konae/functions-prepare");
  expect(env).toContain("KONAE_FUNCTIONS_WASM_CACHE=/kernel/.konae/wasm-cache");
  expect(env).not.toContain("KONAE_FUNCTIONS_CGROUP");
  expect(env).toContain("KONAE_FUNCTIONS_UID=10002");
  expect(env).toContain("KONAE_FUNCTIONS_GID=10002");
});

test("the dev Compose passes the deno runner checksum required by the image build", () => {
  const compose = readFileSync(path.join(repo, "docker-compose.yml"), "utf8");
  expect(compose).toContain("FUNCTIONS_DENO_RUNNER_SHA256: ${KONAE_FUNCTIONS_DENO_RUNNER_SHA256");
});

test("an exported function app selects the packaged Wasm runner from its parsed declaration", () => {
  const files = generated({ settings, actionsSource: `{"version":1,"actions":{}}`, schemaSource: "", functionsSource: JSON.stringify({ version: 1, functions: { hello: { entry: "functions/hello.js", methods: ["GET"], mount: "/api/hello", access: "anonymous", actions: [] } } }), runtime: "", staticArtifact: "", localBuilder: "" });
  const compose = files.find((file) => file.path === "compose.yaml")?.contents as string;
  expect(compose).toContain("KONAE_FUNCTIONS_RUNNER_KIND: ${KONAE_FUNCTIONS_RUNNER_KIND:-wasm}");
});

test("the folder's AGENTS.md says when dist/ needs npm install and when it does not", () => {
  const files = generated({ settings, actionsSource: `{"version":1,"actions":{}}`, schemaSource: "", runtime: "", staticArtifact: "", localBuilder: "" });
  const guide = files.find((file) => file.path === "AGENTS.md")?.contents as string;
  const build = JSON.parse(files.find((file) => file.path === "package.json")?.contents as string).scripts.build;
  expect(build).toBe("node scripts/build.mjs");
  expect(guide).toContain("run `npm install` once, then `npm run build`");
  expect(guide).toContain("`dev` writes it without `npm install`");
  expect(guide).toContain("A declared `app/build.json` selects the local custom build");
});

test("a generated scripts/build.mjs builds its folder", () => {
  const root = mkdtempSync(path.join(os.tmpdir(), "konae-generated-folder-"));
  try {
    const entries = generated({
      settings,
      actionsSource: `{"version":1,"actions":{}}`,
      schemaSource: "",
      runtime: readFileSync(path.join(repo, "src/mcp/runtime.js"), "utf8"),
      staticArtifact: readFileSync(path.join(repo, "src/lib/static-artifact.js"), "utf8"),
      localBuilder: readFileSync(path.join(repo, "src/lib/local-builder.js"), "utf8") });
    for (const entry of entries) {
      const target = path.join(root, entry.path);
      mkdirSync(path.dirname(target), { recursive: true });
      writeFileSync(target, entry.contents);
    }
    mkdirSync(path.join(root, "app"), { recursive: true });
    writeFileSync(path.join(root, "konae.json"), JSON.stringify(settings));
    writeFileSync(path.join(root, "app/index.html"), '<!doctype html><main>Folder</main><script type="module" src="app.js"></script>');
    writeFileSync(path.join(root, "app/app.js"), "document.body.dataset.ready = 'yes';");
    symlinkSync(path.join(repo, "node_modules"), path.join(root, "node_modules"), "dir");
    expect(execFileSync("node", ["scripts/build.mjs"], { cwd: root, encoding: "utf8" })).toContain("Built dist/");
    expect(readFileSync(path.join(root, "dist/index.html"), "utf8")).toContain("Folder");
    expect(readFileSync(path.join(root, "dist/app.js"), "utf8")).toContain("dataset.ready");
    rmSync(path.join(root, "app/app.js"));
    writeFileSync(path.join(root, "app/index.html"), "<main>HTML only</main>");
    execFileSync("node", ["scripts/build.mjs"], { cwd: root });
    expect(readFileSync(path.join(root, "dist/index.html"), "utf8")).toContain("<main>HTML only</main>");
  } finally { rmSync(root, { recursive: true, force: true }); } });

test("the recipe selector can compare the generated script bytes", () => {
  const actionsModuleSource = 'export function actions(context) { return context["$&"].actions; }\n';
  const entries = generated({
    settings, actionsSource: '{"version":1,"actions":{}}', schemaSource: "",
    runtime: "", staticArtifact: "", localBuilder: "", actionsModuleSource });
  const script = entries.find((entry) => entry.path === "scripts/build.mjs")?.contents;
  expect(script).toBe(generatedBuildScript(actionsModuleSource));
  expect(script).toContain(JSON.stringify(actionsModuleSource));
  expect(script).not.toBe(generatedBuildScript());
});

test("npm builds a page and two Functions once and preserves both trees on failure", () => {
  const root = mkdtempSync(path.join(os.tmpdir(), "konae-npm-build-"));
  const write = (file: string, contents: string | Uint8Array) => {
    const target = path.join(root, file);
    mkdirSync(path.dirname(target), { recursive: true });
    writeFileSync(target, contents);
  };
  const read = (file: string) => readFileSync(path.join(root, file), "utf8");
  const functionDeclaration = (name: string, action: string) => ({
    entry: `functions/${name}.ts`, mount: `/api/${name}`, methods: ["GET"], access: "anonymous", actions: [action],
  });
  const manifest = (action: string) => JSON.stringify({
    version: 1, functions: { alpha: functionDeclaration("alpha", action), beta: functionDeclaration("beta", action) } });
  const actions = (action: string) => JSON.stringify({
    version: 1, actions: { [action]: { kind: "query", access: "anonymous", statement: "SELECT title FROM notes LIMIT 1", bindings: [] } } });
  const schema = "CREATE TABLE notes (title TEXT NOT NULL);";
  const beta = 'import { label } from "@fixture/label"; export const handle = () => new Response(label);';
  const logo = new Uint8Array([0x89, 0x50, 0x4e, 0x47]);
  const outputPaths = ["dist/index.html", "dist/logo.png", "server/alpha.mjs", "server/beta.mjs", "server/manifest.json"];

  try {
    const appSettings = { ...settings, modules: { functions: { on: true }, actions: { on: true } } };
    const buildResources = {
      settings: appSettings,
      runtime: readFileSync(path.join(repo, "src/mcp/runtime.js"), "utf8"),
      staticArtifact: readFileSync(path.join(repo, "src/lib/static-artifact.js"), "utf8"),
      localBuilder: readFileSync(path.join(repo, "src/lib/local-builder.js"), "utf8") };
    for (const entry of generated({
      ...buildResources,
      actionsSource: actions("notes.old"), schemaSource: "CREATE TABLE notes (title INTEGER);",
      functionsSource: manifest("notes.old") })) write(entry.path, entry.contents);
    write("konae.json", JSON.stringify(appSettings));
    write("app/tsconfig.json", JSON.stringify({
      extends: "./config/tsconfig.base.json", compilerOptions: { paths: { "@fixture/label": ["../shared.ts"] } } }));
    write("app/config/tsconfig.base.json", JSON.stringify({
      compilerOptions: { target: "ES2022", module: "ESNext", moduleResolution: "Bundler", noEmit: true, baseUrl: "../src" },
      include: ["../src", "../functions"] }));
    write("app/actions.json", actions("notes.list"));
    write("app/schema.sql", schema);
    write("app/functions.json", manifest("notes.list"));
    write("app/index.html", '<main class="notes"><img src="logo.png"></main>');
    write("app/public/logo.png", logo);
    write("app/src/main.ts", `
      import "./page.css";
      import { label } from "@fixture/label";
      void miniapp.actions.call("notes.list").then(([row]) => {
        const title: string = row.title;
        document.body.dataset.title = label + title;
      });
    `);
    write("app/shared.ts", 'export const label = "configured-label";');
    write("app/src/page.css", ".notes { color: red; }");
    write("app/functions/alpha.ts", `
      import { actions, type FunctionContext } from "konae:actions";
      export async function handle(request: Request, context: FunctionContext<"alpha">) {
        const [row] = await actions(context).call("notes.list");
        const title: string = row.title;
        return new Response(title);
      }
    `);
    write("app/functions/beta.ts", beta);
    symlinkSync(path.join(repo, "node_modules"), path.join(root, "node_modules"), "dir");
    write("scripts/local-builder.mjs", buildResources.localBuilder.replaceAll('import("esbuild")', 'import("./trace-esbuild.mjs")'));
    write("scripts/trace-esbuild.mjs", `
      import { build as buildBundle } from "esbuild";
      import { appendFileSync } from "node:fs";
      import path from "node:path";
      export { transform } from "esbuild";
      export function build(options) {
        const paths = options.entryPoints.map(entry => typeof entry === "string" ? path.relative(options.absWorkingDir, entry) : path.normalize(entry.in));
        appendFileSync("trace.log", paths.join(",") + "\\n");
        return buildBundle(options);
      }
    `);
    write("trace.cjs", `
      const { appendFileSync } = require("node:fs");
      const path = require("node:path");
      if (path.basename(process.argv[1] ?? "") === "build.mjs") {
        const trace = (line) => appendFileSync("trace.log", line + "\\n");
        const ts = require("typescript");
        require.cache[require.resolve("typescript")].exports = {
          ...ts, createProgram(...args) { trace("types"); return ts.createProgram(...args); }
        };
      }
    `);
    const build = () => {
      write("trace.log", "");
      return spawnSync("npm", ["run", "build"], {
        cwd: root, encoding: "utf8",
        env: { ...process.env, NODE_OPTIONS: `--require="${path.join(root, "trace.cjs")}"` },
      });
    };
    const trace = ["types", "src/main.ts", "functions/alpha.ts,functions/beta.ts", ""].join("\n");

    const built = build();
    expect(built.status, built.stderr).toBe(0);
    expect(read("trace.log")).toBe(trace);
    const declarations = generated({ ...buildResources, actionsSource: actions("notes.list"), schemaSource: schema, functionsSource: manifest("notes.list") });
    for (const declaration of declarations.filter((entry) => entry.path.endsWith(".d.ts"))) {
      expect(read(declaration.path)).toBe(declaration.contents);
    }
    expect(read("dist/index.html")).toContain(".notes{color:red}");
    expect(read("dist/index.html")).toContain("dataset.title");
    expect(read("dist/index.html")).toContain("configured-label");
    expect(read("server/beta.mjs")).toContain("configured-label");
    expect(readFileSync(path.join(root, "dist/logo.png"))).toEqual(Buffer.from(logo));
    const published = JSON.parse(read("server/manifest.json"));
    expect(published.hashes).toEqual(Object.fromEntries(["alpha", "beta"].map((name) => [
      name, createHash("sha256").update(read(`server/${name}.mjs`)).digest("hex"),
    ])));
    const outputs = () => outputPaths.map((file) => readFileSync(path.join(root, file)));
    const previous = outputs();

    write("app/index.html", "<main>Changed page</main>");
    write("app/functions/beta.ts", 'export const handle = () => { const score: number = "wrong"; return new Response(String(score)); };');
    const typeFailure = build();
    expect(typeFailure.status).toBe(1);
    expect(typeFailure.stderr).toMatch(/app\/functions\/beta\.ts\(1,\d+\): error TS2322/);
    expect(read("trace.log")).toBe("types\n");
    expect(outputs()).toEqual(previous);

    write("app/functions/beta.ts", 'export const other = () => new Response("missing handle");');
    const bundleFailure = build();
    expect(bundleFailure.status).toBe(1);
    expect(bundleFailure.stderr).toContain("Function beta bundle must be a self-contained ESM module exporting handle.");
    expect(read("trace.log")).toBe(trace);
    expect(outputs()).toEqual(previous);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}, 20_000);
