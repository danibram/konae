import { afterAll, beforeAll, expect, test } from "bun:test";
import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { encodeBase64 } from "../src/mcp/client";
import { appFetch, buildKernel, release, startKernel, type Kernel } from "./kernel-harness";
import { readSite, renderPage } from "../scripts/docs-site";

let root: string;
let kernel: Kernel;
let deployment: { id: string; hostname: string; url: string };

async function curlApp(hostname: string, route: string) {
  const process = Bun.spawn(["curl", "-fsS", "-H", `Host: ${hostname}`, `${kernel.url}${route}`], { stdout: "pipe", stderr: "pipe" });
  const body = await new Response(process.stdout).text();
  const error = await new Response(process.stderr).text();
  if (await process.exited !== 0) throw Error(`curl ${route} failed: ${error}`);
  return body;
}

beforeAll(async () => {
  await buildKernel();
  root = await mkdtemp(path.join(tmpdir(), "konae-seo-"));
  const port = Number(process.env.KONAE_SEO_TEST_PORT) || 20500 + Math.floor(Math.random() * 80);
  kernel = await startKernel({ port, data: path.join(root, "data"), setupKey: "seo-test-secret", ownerEmail: "owner@seo.test", env: { KONAE_DOMAIN: "apps.example.org" } });
  const id = "seo_test_app";
  await kernel.owner.call("project_create", { projectId: id, name: "SEO test" });
  const payload = {
    project: { id, name: "SEO test", slug: "seo-test", manifest: { version: 1, visibility: "public" }, files: { "schema.sql": "", "actions.json": JSON.stringify({ version: 1, actions: {} }) } },
    visibility: "public",
    artifact: { version: 1, entrypoint: "index.html", files: {
      "index.html": "<!doctype html><html><head><title>Home</title><meta name=\"description\" content=\"A small app\"></head><body><a href=\"/about\">About</a></body></html>",
      "about.html": "<!doctype html><html><head><title>A \"small\" <app> &amp; more</title><meta property=\"og:title\" content=\"Owner title\"></head><body>About</body></html>",
      "escaped.html": "<!doctype html><html><head><title>A \"small\" <app> &amp; more</title></head><body>Escaped</body></html>",
      "guide/index.html": "<!doctype html><html><head><title>Guide home</title></head><body>Guide</body></html>",
      "untitled.html": "<!doctype html><html><body>No title</body></html>",
      "svg-title.html": "<!doctype html><html><head></head><body><svg><title>Vector label</title></svg></body></html>",
      "robots.txt": "User-agent: special\nDisallow: /private\n", "card.png": "image" } } };
  deployment = (await release(kernel.owner, payload, id)).receipt;
}, 300_000);

afterAll(async () => { await kernel?.stop(); if (root) await rm(root, { recursive: true, force: true }); });

test("seo controls listing, cards, discovery files and canonical validators", async () => {
  const off = await appFetch(kernel, deployment.hostname, "/");
  expect(off.headers.get("x-robots-tag")).toBe("noindex");
  const offState = await kernel.owner.call<any>("modules_read", { projectId: deployment.id });
  expect(offState.modules.seo.current.listed).toBe(false);
  await kernel.owner.call("module_set", { projectId: deployment.id, module: "seo", on: true, options: { image: "card.png" }, expected: offState.modules.seo.state });
  const readback = await kernel.owner.call<any>("modules_read", { projectId: deployment.id });
  expect(readback.modules.seo.state.on).toBe(true);
  expect(readback.modules.seo.current.listed).toBe(true);
  expect(readback.modules.seo.current.canonical.url).toBe(deployment.url);
  await kernel.owner.call("module_set", { projectId: deployment.id, module: "seo", options: { canonical: "domain" }, expected: readback.modules.seo.state });
  const domainChoice = await kernel.owner.call<any>("modules_read", { projectId: deployment.id });
  expect(domainChoice.modules.seo.current.canonical.reason).toContain("not verified");

  const page = await appFetch(kernel, deployment.hostname, "/about");
  expect(page.headers.get("x-robots-tag")).toBeNull();
  const tag = page.headers.get("etag")!;
  const html = await page.text();
  expect(html.length).toBeLessThan(300_000);
  expect(html).toContain(`href="${deployment.url}/about"`);
  expect(html).toContain(`property="og:url" content="${deployment.url}/about"`);
  expect(html).toContain("property=\"og:title\" content=\"Owner title\"");
  expect(html).toContain("property=\"og:description\"");
  expect(html).toContain(`property="og:image" content="${deployment.url}/card.png"`);
  const asset = await appFetch(kernel, deployment.hostname, "/card.png");
  const assetTag = asset.headers.get("etag")!;
  const unchangedAsset = await appFetch(kernel, deployment.hostname, "/card.png", { headers: { "if-none-match": assetTag } });
  expect(unchangedAsset.status).toBe(304);
  const escaped = await appFetch(kernel, deployment.hostname, "/escaped");
  expect(await escaped.text()).toContain("property=\"og:title\" content=\"A &quot;small&quot; &lt;app&gt; &amp; more\"");
  const untitled = await appFetch(kernel, deployment.hostname, "/untitled");
  expect(untitled.headers.get("x-robots-tag")).toBe("noindex");
  const svgTitle = await appFetch(kernel, deployment.hostname, "/svg-title");
  expect(svgTitle.headers.get("x-robots-tag")).toBe("noindex");

  const withoutExtension = await appFetch(kernel, deployment.hostname, "/about.html");
  expect(await withoutExtension.text()).toContain(`href="${deployment.url}/about"`);
  const directoryIndex = await appFetch(kernel, deployment.hostname, "/guide/");
  const directoryHtml = await directoryIndex.text();
  expect(directoryIndex.status).toBe(200);
  expect(directoryHtml).toContain(`href="${deployment.url}/guide/"`);
  const robots = await appFetch(kernel, deployment.hostname, "/robots.txt");
  const ownRobots = await robots.text();
  expect(ownRobots).toContain("Disallow: /private");
  expect(ownRobots).toContain(`Sitemap: ${deployment.url}/sitemap.xml`);
  await rm(path.join(kernel.data, "apps", deployment.id, "dist", "robots.txt"));
  const generatedRobots = await appFetch(kernel, deployment.hostname, "/robots.txt");
  expect(await generatedRobots.text()).toContain(`Sitemap: ${deployment.url}/sitemap.xml`);
  const sitemap = await appFetch(kernel, deployment.hostname, "/sitemap.xml");
  const xml = await sitemap.text();
  expect(xml).toContain(`${deployment.url}/about`);
  expect(xml).toContain(`${deployment.url}/guide/`);
  expect(xml).not.toContain("untitled");
  expect(xml).not.toContain("svg-title");
  const omitted = await kernel.owner.call<any>("modules_read", { projectId: deployment.id });
  expect(JSON.stringify(omitted.modules.seo.current.excluded)).toContain("untitled.html");
  expect(JSON.stringify(omitted.modules.seo.current.excluded)).toContain("no title");
  expect(JSON.stringify(omitted.modules.seo.current.excluded)).toContain("svg-title.html");

  const conditional = await appFetch(kernel, deployment.hostname, "/about", { headers: { "if-none-match": tag } });
  expect(conditional.status).toBe(304);
  await kernel.owner.call("domain_set", { projectId: deployment.id, hostname: "verified.example.org" });
  const domainRecord = path.join(kernel.data, "apps", deployment.id, ".konae", "domain.json");
  await mkdir(path.dirname(domainRecord), { recursive: true });
  await writeFile(domainRecord, JSON.stringify({ hostname: "verified.example.org", token: "test", verified: true, createdAt: Date.now() }));
  const verified = await kernel.owner.call<any>("modules_read", { projectId: deployment.id });
  expect(verified.modules.seo.current.canonical.reason).toBe("Verified custom domain was chosen.");
  const afterDomain = await appFetch(kernel, deployment.hostname, "/about", { headers: { "if-none-match": tag } });
  expect(afterDomain.status).toBe(200);
  const customCanonical = `http://verified.example.org:${new URL(kernel.url).port}/about`;
  expect(await afterDomain.text()).toContain(customCanonical);
  await kernel.owner.call("path_set", { projectId: deployment.id, enabled: true, acceptSharedOrigin: true });
  const pathAddress = await appFetch(kernel, "apps.example.org", `/p/${deployment.id}/about`);
  expect(await pathAddress.text()).toContain(customCanonical);
}, 120_000);

test("module_set accepts each public app card file and serves its image URL", async () => {
  const homeHtml = await readFile(path.resolve(import.meta.dir, "../examples/site/index.html"), "utf8");
  const spanishHomeHtml = await readFile(path.resolve(import.meta.dir, "../examples/site/pages/es/index.html"), "utf8");
  const docsApp = path.resolve(import.meta.dir, "../examples/site");
  const docsTemplate = await readFile(path.join(docsApp, "docs.template"), "utf8");
  const docs = await readSite();
  const docsHtml = renderPage(docsTemplate, docs, docs.pages.find((page) => page.route === "index")!, "test");
  for (const app of [
    { id: "issue10_home", name: "Konae home", html: homeHtml, spanishHtml: spanishHomeHtml, cardPath: "../examples/site/public/card.png" },
    { id: "issue10_docs", name: "Konae docs", html: docsHtml, cardPath: "../examples/site/public/docs/card.png" },
  ]) {
    const card = encodeBase64(await readFile(path.resolve(import.meta.dir, app.cardPath)));
    await kernel.owner.call("project_create", { projectId: app.id, name: app.name });
    const { receipt } = await release(kernel.owner, {
      project: { id: app.id, name: app.name, slug: app.id, manifest: { version: 1, visibility: "public" }, files: { "schema.sql": "", "actions.json": JSON.stringify({ version: 1, actions: {} }) } },
      visibility: "public",
      artifact: { version: 1, entrypoint: "index.html", files: { "index.html": app.html, ...(app.spanishHtml ? { "es/index.html": app.spanishHtml } : {}), "card.png": card }, encodings: { "card.png": "base64" } },
    }, app.id);
    const offState = await kernel.owner.call<any>("modules_read", { projectId: receipt.id });
    await kernel.owner.call("module_set", { projectId: receipt.id, module: "seo", on: true, options: { image: "card.png" }, expected: offState.modules.seo.state });
    const html = await curlApp(receipt.hostname, "/");
    expect(html).toContain(`property="og:image" content="${receipt.url}/card.png"`);
    expect(html).toContain(app.id === "issue10_home" ? "Your app,<br>ready to go." : "Konae");
    if (app.spanishHtml) {
      const spanishHtml = await curlApp(receipt.hostname, "/es/");
      expect(spanishHtml).toContain('<html lang="es"');
      expect(spanishHtml).toContain("Tu app, lista<br>para llevar.");
    }
    const image = await appFetch(kernel, receipt.hostname, "/card.png");
    expect(image.headers.get("content-type")).toContain("image/png");
  }
});

test("Konae Home honors Accept on the home and 404 pages and serves the documented search API", async () => {
  const site = path.resolve(import.meta.dir, "../examples/site");
  const source = (file: string) => readFile(path.join(site, file), "utf8");
  const id = "konae_home_agents";
  const publicFiles = ["index.md", "404.md", "openapi.json"];
  const files = Object.fromEntries(await Promise.all(publicFiles.map(async file => [file, await source("public/" + file)])));
  const project = {
    id, name: "Konae Home", slug: "konae-home-agents", manifest: { version: 1, visibility: "public" },
    files: { "schema.sql": await source("schema.sql"), "actions.json": await source("actions.json") },
  };
  await kernel.owner.call("project_create", { projectId: id, name: project.name });
  const { receipt } = await release(kernel.owner, {
    project, visibility: "public",
    artifact: { version: 1, entrypoint: "index.html", files: {
      ...files, "index.html": await source("index.html"),
    } },
  }, id);
  const get = (route: string, accept: string, extra = {}) => appFetch(kernel, receipt.hostname, route, { headers: { accept, ...extra } });
  const missing = "/__ora-404-probe-17f1qi52";
  expect((await get(missing, "text/markdown")).headers.get("content-type")).toContain("text/html");
  const projectId = receipt.id;
  const before = await kernel.owner.call<any>("modules_read", { projectId });
  await kernel.owner.call("module_set", { projectId, module: "seo", on: true, expected: before.modules.seo.state });
  const after = await kernel.owner.call<any>("modules_read", { projectId });
  expect(after.modules.seo.state.on).toBe(true);
  const html = await get(missing, "text/html");
  expect(html.status).toBe(404);
  expect(html.headers.get("vary")).toContain("Accept");
  expect(html.headers.get("content-type")).toContain("text/html");
  expect(await html.text()).toContain("<!doctype html>");
  const md = await get(missing, "text/markdown");
  expect(md.status).toBe(404);
  expect(md.headers.get("vary")).toContain("Accept");
  expect(md.headers.get("content-type")).toContain("text/markdown");
  expect(md.headers.get("cache-control")).toContain("no-store");
  const body = await md.text();
  expect(body).toBe(files["404.md"]);
  expect(body).toMatch(/^# 404.*\n\n.{20,}/);
  expect(body).toContain("](/docs/)");
  for (const [accept, mime] of [
    ["text/html, text/markdown", "text/markdown"],
    ["text/html;q=0.8, text/markdown;q=0.1", "text/html"],
    ["text/markdown;q=0.2, */*", "text/html"],
    ["text/html;q=0, text/*", "text/markdown"],
  ]) {
    expect((await get("/", accept)).headers.get("content-type")).toContain(mime);
  }
  const unacceptable = await get("/", "application/xml");
  expect(unacceptable.status).toBe(406);
  expect(unacceptable.headers.get("vary")).toContain("Accept");

  const spec = await get("/openapi.json", "application/json");
  expect(spec.headers.get("content-type")).toContain("application/json");
  expect((await get("/absent.txt", "text/markdown", { "if-none-match": spec.headers.get("etag")! })).status).toBe(404);
  const api = await spec.json();
  expect(api.openapi).toBe("3.1.1");
  const search = api.paths["/_konae/mcp"].post;
  const examples = search.requestBody.content["application/json"].examples;
  for (const step of ["initialize", "ready", "search"]) {
    const response = await appFetch(kernel, receipt.hostname, "/_konae/mcp", {
      method: "POST", headers: { accept: "application/json, text/event-stream", "MCP-Protocol-Version": "2025-11-25" },
      body: JSON.stringify(examples[step].value),
    });
    expect(response.status).toBe(step === "ready" ? 202 : 200);
    if (step === "search") expect((await response.json()).result.structuredContent.result).toEqual([]);
  }
}, 60_000);

test("Konae Home advertises the catalogs, skill and owner MCP card and updates its sitemap on publish", async () => {
  const site = path.resolve(import.meta.dir, "../examples/site");
  const files: Record<string, string> = {};
  for (const name of [
    "index.html", "pages/es/index.html", "public/index.md", "public/es/index.md", "public/robots.txt",
    "public/openapi.json", "public/discovery/ai-catalog.json", "public/discovery/api-catalog.json",
    "public/discovery/agent-skills/index.json", "public/discovery/agent-skills/konae-first-app/SKILL.md",
  ]) {
    files[name.replace(/^(pages|public)\//, "")] = await readFile(path.join(site, name), "utf8");
  }
  files["card.png"] = "image";
  const id = "discovery_home";
  await kernel.owner.call("project_create", { projectId: id, name: "Konae Home" });
  const payload = {
    project: { id, name: "Konae Home", slug: "discovery-home", manifest: { version: 1, visibility: "public" },
      files: { "schema.sql": "", "actions.json": JSON.stringify({ version: 1, actions: {} }) } },
    visibility: "public", artifact: { version: 1, entrypoint: "index.html", files },
  };
  const { receipt } = await release(kernel.owner, payload, id);
  const get = (route: string, headers = {}) => appFetch(kernel, receipt.hostname, route, { headers });
  expect((await get("/")).headers.has("link")).toBeFalse();
  expect((await get("/.well-known/ai-catalog.json")).status).toBe(404);
  await enableSiteSeo(kernel.owner, id);
  await enableSiteSeo(kernel.owner, id);
  const home = await get("/");
  expect(home.headers.get("link")).toContain('</.well-known/api-catalog>; rel="api-catalog"');
  expect(home.headers.get("link")).toContain('</.well-known/ai-catalog.json>; rel="ai-catalog"');
  for (const route of ["/", "/es/"]) {
    const html = await get(route);
    expect(html.headers.get("content-type")).toContain("text/html");
    expect(html.headers.get("vary")).toContain("Accept");
    const accept = "text/markdown";
    const md = await get(route, { accept, "if-none-match": html.headers.get("etag")! });
    expect(md.status).toBe(200);
    expect(md.headers.get("content-type")).toBe("text/markdown; charset=utf-8");
    expect(md.headers.get("vary")).toContain("Accept");
    expect(md.headers.get("link")).toBe(html.headers.get("link"));
    expect(await md.text()).toBe(files[route.slice(1) + "index.md"]);
    const cached = await get(route, { accept, "if-none-match": md.headers.get("etag")! });
    expect(cached.status).toBe(304);
    expect(cached.headers.get("vary")).toContain("Accept");
  }

  const robots = await (await get("/robots.txt")).text();
  expect(robots).toContain("Content-Signal: ai-train=no, search=yes, ai-input=no");
  expect(robots).toContain(`Sitemap: ${receipt.url}/sitemap.xml`);
  expect(await (await get("/sitemap.xml")).text()).toContain(`<loc>${receipt.url}/es/</loc>`);
  const api = await get("/.well-known/api-catalog");
  expect(api.headers.get("content-type")).toBe("application/linkset+json");
  const [service] = (await api.json()).linkset;
  const spec = await (await get(new URL(service["service-desc"][0].href).pathname)).json();
  expect(spec.paths[new URL(service.anchor).pathname].post.operationId).toBe("searchDocs");
  expect((await get(new URL(service.status[0].href).pathname)).status).toBe(200);
  const ai = await get("/.well-known/ai-catalog.json");
  expect(ai.headers.get("content-type")).toBe("application/ai-catalog+json");
  expect(ai.headers.get("access-control-allow-origin")).toBe("*");
  const manifest = await ai.json();
  const entry = manifest.entries.find((item: any) => item.type === "application/mcp-server-card+json");
  expect(entry.data.remotes).toEqual([{ type: "streamable-http", url: "https://app.konae.es/mcp" }]);
  const cardPath = new URL(entry.data.remotes[0].url).pathname + "/server-card";
  expect((await get(cardPath)).status).toBe(404);
  const card = await fetch(kernel.url + cardPath, { headers: { origin: receipt.url } });
  const protectedEndpoint = await fetch(kernel.url + "/mcp", { method: "POST", headers: { origin: receipt.url } });
  expect(protectedEndpoint.status).toBe(403);
  expect(card.headers.get("content-type")).toBe(entry.type);
  expect(card.headers.get("access-control-allow-origin")).toBe("*");
  expect(card.headers.get("cache-control")).toBe("public, max-age=3600");
  expect((await card.json()).remotes).toEqual([{ type: "streamable-http", url: kernel.url + "/mcp" }]);
  const index = await (await get("/.well-known/agent-skills/index.json")).json();
  const [skill] = index.skills;
  const body = await (await get(new URL(skill.url).pathname)).arrayBuffer();
  expect(skill.digest).toBe(`sha256:${new Bun.CryptoHasher("sha256").update(body).digest("hex")}`);

  delete files["es/index.html"];
  await release(kernel.owner, payload, id);
  expect(await (await get("/sitemap.xml")).text()).not.toContain("/es/</loc>");
}, 120_000);

async function enableSiteSeo(client: Kernel["owner"], projectId: string) {
  const { can } = await client.call<{ can: { read: boolean; publish: boolean } }>("session_inspect", {});
  if (!can.read) throw Error("Reading the site's SEO settings requires read access.");
  const read = async () => {
    const result = await client.call<{ modules: { seo: { state: { on: boolean; image?: string | null } } } }>("modules_read", { projectId });
    return result.modules.seo.state;
  };
  const expected = await read();
  if (expected.on) return;
  if (!can.publish) throw Error("Enabling SEO requires publish access.");
  await client.call("module_set", { projectId, module: "seo", on: true, expected, options: { image: expected.image ?? "card.png" } });
  if (!(await read()).on) throw Error("The site still has SEO turned off.");
}
