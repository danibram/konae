#!/usr/bin/env bun
import { copyFile, mkdir, readFile, readdir, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import { slug } from "../examples/site/slug.js";
import { descriptionOf, renderMarkdown } from "../examples/site/render.js";
import { McpClient } from "../src/mcp/client";

const repo = path.resolve(import.meta.dir, "..");
export const docsRoot = path.join(repo, "docs");
const dirFlag = process.argv.indexOf("--dir");
export const appRoot = dirFlag > 0 ? path.resolve(process.argv[dirFlag + 1]) : path.join(repo, "examples/site");

type NavEntry = string | { page: string; label: string };
type SiteConfig = { title: string; summary: string; repository: string; nav: { section: string; pages: NavEntry[] }[]; include: string[]; unlisted?: string[]; routes?: Record<string, string> };
export type Page = { route: string; source: string; title: string; label: string; markdown: string };
export type Site = { config: SiteConfig; pages: Page[] };

export const routeOf = (source: string, routes: Record<string, string> = {}) =>
  routes[source] ?? (source === "README.md" ? "index" : source.replace(/(^|\/)README\.md$/, "$1index").replace(/\.md$/, ""));

async function markdownUnder(folder: string): Promise<string[]> {
  const found: string[] = [];
  for (const entry of await readdir(path.join(docsRoot, folder), { withFileTypes: true })) {
    const relative = path.posix.join(folder, entry.name);
    if (entry.isDirectory()) found.push(...await markdownUnder(relative));
    else if (entry.name.endsWith(".md")) found.push(relative);
  }
  return found.sort();
}

export async function readSite(): Promise<Site> {
  const config = JSON.parse(await readFile(path.join(docsRoot, "site.json"), "utf8")) as SiteConfig;
  const labels = new Map<string, string | undefined>();
  for (const { pages } of config.nav) for (const entry of pages) labels.set(typeof entry === "string" ? entry : entry.page, typeof entry === "string" ? undefined : entry.label);
  for (const folder of config.include) for (const source of await markdownUnder(folder)) if (!labels.has(source)) labels.set(source, undefined);
  for (const source of config.unlisted ?? []) if (!labels.has(source)) labels.set(source, undefined);
  const pages: Page[] = [];
  for (const [source, label] of labels) {
    const markdown = await readFile(path.join(docsRoot, source), "utf8");
    const title = /^# (.+)$/m.exec(markdown)?.[1].replace(/`/g, "");
    if (!title) throw Error(`docs/${source} has no "# " title.`);
    pages.push({ route: routeOf(source, config.routes), source, title, label: label ?? title, markdown });
  }
  return { config, pages };
}

const esc = (value: string) => value.replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]!));
const rootOf = (route: string) => "../".repeat(route.split("/").length - 1);
const hrefOf = (root: string, route: string) => (route === "index" ? root || "./" : root + route);

async function assetsVersion() {
  const hash = new Bun.CryptoHasher("sha256");
  for (const file of ["shell.js", "slug.js", "render.js", "site.css", "styles.css", "package.json"]) hash.update(await readFile(path.join(appRoot, file)));
  return hash.digest("hex").slice(0, 10);
}

function linkedBody(site: Site, page: Page, root: string) {
  const routes = new Map(site.pages.map((entry) => [entry.source, entry.route]));
  return renderMarkdown(page.markdown).replace(/(<a\b[^>]*?\bhref=")([^"]+)(")/g, (link, before: string, href: string, after: string) => {
    if (href.startsWith("#") || /^[a-z][a-z0-9+.-]*:/i.test(href)) return link;
    const target = new URL(href, `http://repo/docs/${page.source}`);
    const file = decodeURIComponent(target.pathname.slice(1));
    const route = file.startsWith("docs/") ? routes.get(file.slice(5)) : undefined;
    const url = route ? hrefOf(root, route) : `${site.config.repository.replace(/\/$/, "")}/blob/main/${file}`;
    return `${before}${url}${target.hash}${after}`;
  });
}

export function renderPage(template: string, site: Site, page: Page, v: string, root = rootOf(page.route)) {
  const bySource = new Map(site.pages.map((entry) => [entry.source, entry]));
  const nav = site.config.nav.map(({ section, pages }) => {
    const items = pages.map((entry) => {
      const target = bySource.get(typeof entry === "string" ? entry : entry.page)!;
      const current = target.route === page.route ? ' aria-current="page"' : "";
      return `<li><a href="${hrefOf(root, target.route)}"${current}>${esc(target.label)}</a></li>`;
    });
    return `      <h2>${esc(section)}</h2>\n      <ul>${items.join("")}</ul>`;
  }).join("\n");
  const values: Record<string, string> = { title: esc(page.title), description: esc(descriptionOf(page.markdown)), body: linkedBody(site, page, root), root, assets: `${root}../`, route: page.route, docs: hrefOf(root, "index"), nav, v };
  return template.replace(/\{\{(\w+)\}\}/g, (_, key) => values[key]);
}

function plain(markdown: string) {
  return markdown
    .replace(/<!--[\s\S]*?-->/g, "")
    .replace(/^```.*$/gm, "")
    .replace(/^\s*\|.*\|\s*\n\s*\|?[\s:|-]+\|[\s:|-]*$/gm, "")
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/^\s*\|?[\s:|-]+\|[\s:|-]*$/gm, "")
    .replace(/^\s*\|(.*)\|\s*$/gm, (_, row: string) => {
      const [first, ...rest] = row.split("|").map((cell) => cell.trim()).filter(Boolean);
      return rest.length ? `${first}: ${rest.map((cell) => cell.replace(/[.:;,]$/, "")).join(". ")}.` : (first ?? "");
    })
    .replace(/^\s*(?:[-*+]|\d+\.)\s+/gm, "")
    .replace(/`/g, "")
    .replace(/[*|]|^#+ |^ *> ?/gm, " ")
    .replace(/\s+/g, " ")
    .trim();
}

export function sections(page: Page) {
  const rows: { path: string; page: string; title: string; body: string }[] = [];
  const seen = new Map<string, number>();
  let fenced = false;
  let diagram = false;
  let current = { path: page.route, title: page.title, lines: [] as string[] };
  const close = () => { const body = plain(current.lines.join("\n")); if (body) rows.push({ path: current.path, page: page.title, title: current.title, body }); };
  for (const line of page.markdown.split("\n")) {
    if (line.trimStart().startsWith("```")) { fenced = !fenced; diagram = fenced && line.trim() === "```mermaid"; }
    if (diagram) continue;
    const heading = fenced ? null : /^(#{1,6}) (.+)$/.exec(line);
    if (heading) {
      const id = slug(heading[2].replace(/[`*]/g, "").replace(/\[([^\]]*)\]\([^)]*\)/g, "$1"), seen);
      if (heading[1].length > 1) {
        close();
        current = { path: `${page.route}#${id}`, title: plain(heading[2]), lines: [] };
        continue;
      }
    }
    if (!/^# /.test(line) || fenced) current.lines.push(line);
  }
  close();
  return rows;
}

const quote = (value: string) => `'${value.replace(/'/g, "''")}'`;

export function seedStatements(site: Site) {
  const statements = ["DELETE FROM sections"];
  let batch: string[] = [];
  let size = 0;
  const flush = () => {
    if (batch.length) statements.push(`INSERT OR REPLACE INTO sections (path, page, title, body) VALUES\n${batch.join(",\n")}`);
    batch = [];
    size = 0;
  };
  for (const row of site.pages.flatMap(sections)) {
    const values = `(${[row.path, row.page, row.title, row.body].map(quote).join(", ")})`;
    const bytes = Buffer.byteLength(values);
    if (bytes > 80_000) throw Error(`Split the docs section at ${row.path} before seeding search.`);
    if (size + bytes > 80_000) flush();
    batch.push(values);
    size += bytes + 2;
  }
  flush();
  return statements;
}

const siteOrigin = "https://konae.es";

export function llms(site: Site) {
  const bySource = new Map(site.pages.map((entry) => [entry.source, entry]));
  const lines = [
    `# ${site.config.title}`, "", `> ${site.config.summary}`, "",
    "## Developer resources", "",
    "- [Konae guides](docs/)",
    `- [OpenAPI specification](${siteOrigin}/openapi.json)`,
    "- [Konae MCP server](docs/mcp-tools)",
    "- [Konae SDK](docs/sdk)",
    "- [Konae CLI](docs/cli)",
    "- [AI catalog and MCP server card](discovery/ai-catalog.json)",
    "- [API catalog](discovery/api-catalog.json)",
    "- [Agent skills](discovery/agent-skills/index.json)", "",
  ];
  for (const { section, pages } of site.config.nav) {
    lines.push(`## ${section}`);
    for (const entry of pages) {
      const page = bySource.get(typeof entry === "string" ? entry : entry.page)!;
      const lead = plain(/^# .+\n+([^\n#|`-][^\n]*)/m.exec(page.markdown)?.[1] ?? "");
      lines.push(`- [${page.label}](docs/content/${page.route}.md)${lead ? `: ${lead.split(/(?<=\.)\s/)[0]}` : ""}`);
    }
    lines.push("");
  }
  return lines.join("\n");
}

export async function skillIndex(root: string) {
  const folder = path.join(root, "public/discovery/agent-skills");
  const entries = await readdir(folder, { withFileTypes: true });
  const skills = [];
  for (const dir of entries.filter((entry) => entry.isDirectory()).map((entry) => entry.name).sort()) {
    const bytes = await readFile(path.join(folder, dir, "SKILL.md"));
    const front = /^---\r?\n([\s\S]+?)\r?\n---\r?\n/.exec(bytes.toString("utf8"));
    if (!front) throw Error(`Missing front matter in ${dir}/SKILL.md`);
    const { name, description } = Bun.YAML.parse(front[1]) ?? {};
    if (name !== dir || name.length > 64 || !/^[a-z0-9]+(?:-[a-z0-9]+)*$/.test(name) || typeof description !== "string" || !description.trim()) {
      throw Error(`Check the name and description in ${dir}/SKILL.md`);
    }
    skills.push({
      name, type: "skill-md", description,
      url: `${siteOrigin}/discovery/agent-skills/${name}/SKILL.md`,
      digest: `sha256:${new Bun.CryptoHasher("sha256").update(bytes).digest("hex")}`,
    });
  }
  return { $schema: "https://schemas.agentskills.io/discovery/0.2.0/schema.json", skills };
}

export async function writeSite(site: Site) {
  const template = await readFile(path.join(appRoot, "docs.template"), "utf8");
  const v = await assetsVersion();
  const skills = await skillIndex(appRoot);
  for (const generated of ["pages/docs", "pages/docs.html", "public/docs/content", "public/docs/vendor", "public/llms.txt", "seed.sql"]) await rm(path.join(appRoot, generated), { recursive: true, force: true });
  const write = async (relative: string, contents: string) => {
    await mkdir(path.dirname(path.join(appRoot, relative)), { recursive: true });
    await writeFile(path.join(appRoot, relative), contents);
  };
  for (const page of site.pages) {
    await write(`public/docs/content/${page.route}.md`, page.markdown);
    await write(`pages/docs/${page.route}.html`, renderPage(template, site, page, v));
    if (page.route === "index") await write("pages/docs.html", renderPage(template, site, page, v, "docs/"));
  }
  await write("public/llms.txt", llms(site));
  await write("public/discovery/agent-skills/index.json", JSON.stringify(skills, null, 2) + "\n");
  if (site.pages.some((page) => /^```mermaid$/m.test(page.markdown))) {
    const renderer = path.join(appRoot, "node_modules/@mermaid-js/tiny/dist/mermaid.tiny.js");
    await mkdir(path.join(appRoot, "public/docs/vendor"), { recursive: true });
    await copyFile(renderer, path.join(appRoot, "public/docs/vendor/mermaid.js")).catch(() => {
      throw Error(`The docs hold a diagram and ${path.relative(repo, renderer)} is missing. Run bun install in examples/site.`);
    });
  }
  await write("seed.sql", `-- The search rows, one per section. bun run docs:site --seed loads them.\n${seedStatements(site).join(";\n")};\n`);
}

async function publishedSite(folder: string) {
  const missing = () => { throw Error(`The docs are not published from ${folder} yet. examples/site/README.md has the commands.`); };
  const deployment = JSON.parse(await readFile(path.join(folder, ".konae/published.json"), "utf8").catch(missing));
  const saved = JSON.parse(await readFile(path.join(folder, ".konae/credentials.json"), "utf8").catch(missing)) as { url: string; token: string };
  const token = process.env.KONAE_MCP_TOKEN ?? saved.token;
  const client = new McpClient(`${saved.url.replace(/\/$/, "")}/mcp`, { token });
  return { client, deployment };
}

export async function enableSiteSeo(client: McpClient, projectId: string) {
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

async function seed(site: Site, folder: string) {
  const { client, deployment } = await publishedSite(folder);
  const call = (name: string, args: object) => client.call<{ rows?: unknown[] }>(name, args);
  for (const sql of seedStatements(site)) await call("database_execute", { projectId: deployment.id, operation: "sql", input: { sql } });
  const count = await call("database_execute", { projectId: deployment.id, operation: "sql", input: { sql: "SELECT count(*) AS sections FROM sections LIMIT 1" } });
  console.log("Search rows on the Deployment:", JSON.stringify(count.rows ?? count));
}

if (import.meta.main && process.argv.includes("--enable-seo")) {
  const folder = process.argv[process.argv.indexOf("--enable-seo") + 1];
  if (!folder || folder.startsWith("--")) throw Error("Name the site folder after --enable-seo.");
  if (process.argv.includes("--seed")) throw Error("Run --seed and --enable-seo separately.");
  const { client, deployment } = await publishedSite(path.resolve(folder));
  await enableSiteSeo(client, deployment.id);
  console.log(`SEO is on for ${deployment.id}.`);
} else if (import.meta.main) {
  const site = await readSite();
  await writeSite(site);
  console.log(`Wrote ${site.pages.length} pages into ${path.relative(repo, appRoot) || appRoot}.`);
  const seedAt = process.argv.indexOf("--seed");
  if (seedAt >= 0) {
    const folder = process.argv[seedAt + 1];
    if (!folder) throw Error("Name the app folder the docs publish from: bun run docs:site --seed /tmp/konae-site");
    await seed(site, path.resolve(folder));
  }
}
