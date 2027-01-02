import { describe, expect, test } from "bun:test";
import { readFileSync, statSync } from "node:fs";
import path from "node:path";
import { spanishHome } from "./home-site";

const home = path.resolve(import.meta.dir, "../examples/site");

describe("the Konae home", () => {
  test("the Spanish page is a crawlable page with reciprocal language links", () => {
    const english = readFileSync(path.join(home, "index.html"), "utf8");
    const spanish = readFileSync(path.join(home, "pages/es/index.html"), "utf8");
    expect(spanish).toBe(spanishHome(english));
    expect(spanish).toContain('<html lang="es"');
    expect(spanish).toContain("Tu app, lista<br>para llevar.");
    expect(spanish).toContain('href="../styles.css?');
    expect(spanish).toContain('data-t="app.title">Fútbol del sábado<');
    for (const asset of ["dia.webp", "noche.webp"]) {
      expect(readFileSync(path.join(home, "public/refugio", asset))).toEqual(readFileSync(path.resolve(home, "../../src/ui/refugio", asset)));
    }
    expect(spanish).toContain('aria-label="Recorrido de la app"');
    expect(english).toContain('id="demo"');
    expect(english).not.toContain("fonts.googleapis.com");
    expect(spanish).toContain('hreflang="en" href="../"');
    expect(english).toContain('hreflang="es" href="es/"');
    expect(spanish).not.toContain("data-lang");
  });

  test("each home app card image is at least 300 pixels wide and under 600 KB", () => {
    for (const folder of ["public", "public/docs"]) {
      const target = path.join(home, folder, "card.png");
      const image = readFileSync(target);
      expect(image.byteLength).toBeLessThan(600 * 1024);
      expect(image.readUInt32BE(16)).toBeGreaterThanOrEqual(300);
      expect(image[25]).toBe(2);
      expect(statSync(target).size).toBe(image.byteLength);
      expect(readFileSync(path.join(home, folder, "card.svg"), "utf8")).not.toContain('rx="42"');
    }
  });

  test("the page script redirects old Spanish links and preserves invitation language", () => {
    const script = readFileSync(path.join(home, "home.js"), "utf8");
    expect(script).toContain('new URLSearchParams(location.search).get("lang") === "es"');
    expect(script).toContain('location.replace("/es/")');
    expect(script).toContain('`${links.invite}?lang=${lang}`');
  });
});

test("the public site keeps its WebMCP tools and legal downloads", async () => {
  const { registerSiteTools } = await import("../examples/site/webmcp.js");
  const tools = new Map();
  const window = {
    addEventListener() {},
    toolManager: { registerTool(tool: { name: string }) { tools.set(tool.name, tool); } },
    miniapp: { actions: { async call(name: string, input: { q: string }) {
      expect(name).toBe("docs.search");
      expect(input).toEqual({ q: "functions" });
      return [{ path: "functions#limits", title: "Limits", snippet: "Request limits" }];
    } } },
  };
  const links = { docs: "https://konae.es/docs/", invite: "https://konae.app/p/invitation/",
    editor: "https://app.konae.es/", "first-app": "first", cli: "cli" };
  registerSiteTools(window, links, "es");
  await Promise.resolve();
  const { matches } = await tools.get("search_konae_docs").execute({ query: " functions " });
  expect(matches[0].url).toBe("https://konae.es/docs/functions#limits");
  expect((await tools.get("konae_get_started").execute()).invitation).toBe(links.invite + "?lang=es");
  for (const page of ["politica-de-privacidad", "terminos-y-condiciones"]) {
    expect(readFileSync(path.join(home, "pages", page + ".html"), "utf8")).toContain('href="' + page + '.md"');
    expect(readFileSync(path.join(home, "public", page + ".md"), "utf8")).toStartWith("# ");
  }
});
