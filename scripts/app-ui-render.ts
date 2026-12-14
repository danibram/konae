import { readFileSync } from "node:fs";
import path from "node:path";
import { build } from "esbuild";

const root = path.resolve(import.meta.dir, "..");
const read = (file: string) => readFileSync(path.join(root, file), "utf8");

const kept = /^\.(ui-(button|input|select|textarea|field|badge|card|empty|skeleton|loading|alert|check|radio|avatar|progress|table|stats|spark|disclosure|list|composer|form|actions|skip|bar|steps|pre|tile|tiles|page|eyebrow|title|lede|identity|status|section-head|code|kbd|tick)\b)/;
const keptKeyframes = new Set(["ui-skeleton-shimmer", "ui-loading-in"]);

type Block = { head: string; body: string | null; text: string };

function blocks(css: string): Block[] {
  const out: Block[] = [];
  let index = 0;
  while (index < css.length) {
    while (index < css.length && /\s/.test(css[index])) index++;
    if (index >= css.length) break;
    if (css.startsWith("/*", index)) {
      const end = css.indexOf("*/", index) + 2;
      out.push({ head: "", body: null, text: css.slice(index, end) });
      index = end;
      continue;
    }
    const open = css.indexOf("{", index);
    if (open < 0) break;
    let depth = 1;
    let cursor = open + 1;
    while (depth > 0 && cursor < css.length) {
      if (css[cursor] === "{") depth++;
      else if (css[cursor] === "}") depth--;
      cursor++;
    }
    out.push({ head: css.slice(index, open).trim(), body: css.slice(open + 1, cursor - 1), text: css.slice(index, cursor) });
    index = cursor;
  }
  return out;
}

const target = (selector: string) => selector.trim().replace(/^(:root|\[data-ds="clean"\])\s*/, "");

function keep(selector: string): boolean {
  return selector.split(",").some((part) => {
    const rest = target(part);
    return rest === "" || kept.test(rest) || /^(button, input, select, textarea|\*)/.test(part.trim());
  });
}

function filter(css: string): string {
  const out: string[] = [];
  for (const block of blocks(css)) {
    if (block.body === null) continue;
    if (block.head.startsWith("@media")) {
      const inner = filter(block.body);
      if (inner) out.push(`${block.head} {\n${inner.split("\n").map((line) => `  ${line}`).join("\n")}\n}`);
    } else if (block.head.startsWith("@keyframes")) {
      if (keptKeyframes.has(block.head.split(/\s+/)[1])) out.push(block.text);
    } else if (block.head.startsWith("@")) {
      continue;
    } else if (keep(block.head)) {
      out.push(block.text);
    }
  }
  return out.join("\n");
}

function section(css: string, from: string, to?: string) {
  const start = css.indexOf(from);
  if (start < 0) throw new Error(`design system CSS lost the marker ${from}`);
  const end = to ? css.indexOf(to, start) : css.length;
  if (end < 0) throw new Error(`design system CSS lost the marker ${to}`);
  return css.slice(start, end);
}

const base = `*, *::before, *::after { box-sizing: border-box; }
html { -webkit-text-size-adjust: 100%; }
body { margin: 0; min-height: 100vh; background: var(--ds-canvas); color: var(--ds-text); }
h1, h2, h3, p { margin-top: 0; }
img { max-width: 100%; }
a { color: inherit; text-underline-offset: 3px; }
[hidden] { display: none !important; }
.sr-only { position: absolute; width: 1px; height: 1px; padding: 0; margin: -1px; overflow: hidden; clip: rect(0, 0, 0, 0); white-space: nowrap; border: 0; }
.ui-button:focus-visible, .ui-input:focus-visible, a:focus-visible { outline: 2px solid var(--ds-blue); outline-offset: 2px; }`;


const neutral = () => read("src/ui/neutral.css").replaceAll(', [data-flavor="neutral"]', "");
const refuge = () => read("src/ui/refugio.css").replaceAll('[data-flavor="refugio"]', ":root");

export function renderAuthTheme() {
  return neutral() + refuge().split(":root .ui-title")[0];
}

export function renderBundles() {
  const system = read("src/design-system.css");
  const controls = read("src/components/ui/variant-clean.css");
  const clean = [
    "/* Konae design: neutral */",
    neutral(), filter(section(system, ":root {", ".ui-dialog-backdrop {")),
    filter(section(system, "@keyframes ui-skeleton-shimmer", ".boot-gap")),
    filter(read("src/components/ui/ui.css")),
    filter([section(controls, '[data-ds="clean"] .ui-button {', '[data-ds="clean"] .account-home'),
      section(controls, '[data-ds="clean"] .ui-title')].join("\n").replaceAll('[data-ds="clean"]', ":root")),
    base, "",
  ].join("\n");
  const refugio = refuge();
  const site = clean + refugio + read("src/ui/brand.css").replaceAll('url("./refugio/', 'url("refugio/');
  return { clean, refugio, site };
}

export function renderAppUi(): string {
  const { clean, refugio } = renderBundles();
  return `export const appUiStyles = { clean: ${JSON.stringify(clean)} } as const;\nexport const refugioRules = ${JSON.stringify(refugio)};\n`;
}

export async function renderSqlDemo(): Promise<string> {
  const [fingerprint] = read("src/lib/sql-checks.generated.mjs").split("\n", 1);
  const { outputFiles: [bundle] } = await build({
    stdin: {
      contents: [
        'export { limitIndex, unboundedQueryReason } from "./src/lib/query-bound";',
        'export { sqlTokens } from "./src/lib/sql-tokens";',
      ].join("\n"),
      resolveDir: root,
      sourcefile: "sql-demo",
    },
    banner: { js: fingerprint },
    bundle: true, minify: true, platform: "browser", format: "esm", write: false });
  return bundle.text;
}
