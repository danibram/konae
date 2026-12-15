import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import path from "node:path";
import { cloneStarter } from "../starter";
import { renderAppUi, renderAuthTheme, renderBundles, renderSqlDemo } from "../../../scripts/app-ui-render";
import { accentForeground, styleTemplate, designGuide } from "./design";
import { appUiStyles } from "./app-ui.generated";
import { applyTemplate, templateChoices } from "./index";

describe("the design system a published app carries", () => {
  test("the published styles and SQL demo match the renderer (run `bun run ui:render`)", async () => {
    expect(readFileSync(path.resolve(import.meta.dir, "app-ui.generated.ts"), "utf8")).toBe(renderAppUi());
    expect(readFileSync(path.resolve(import.meta.dir, "../../../examples/site/styles.css"), "utf8")).toBe(renderBundles().site);
    expect(readFileSync(path.resolve(import.meta.dir, "../../../kernel-rs/kernel/src/own-page/theme.generated.css"), "utf8")).toBe(renderAuthTheme());
    expect(readFileSync(path.resolve(import.meta.dir, "../../../examples/invitation/styles.css"), "utf8")).toBe(renderBundles().clean + renderBundles().refugio);
    expect(readFileSync(path.resolve(import.meta.dir, "../../../examples/site/public/sql-demo.generated.mjs"), "utf8")).toBe(await renderSqlDemo());
  });

  test("the invitation and sign-in pages carry the home fonts", () => {
    const read = (file: string) => readFileSync(path.resolve(import.meta.dir, "../../..", file));
    for (const font of ["dm-sans.woff2", "bricolage-grotesque-latin-wght-normal.woff2"]) {
      expect(read("examples/invitation/public/refugio/" + font)).toEqual(read("src/ui/refugio/" + font));
    }
    expect(read("kernel-rs/kernel/src/own-page/dm-sans.woff2")).toEqual(read("src/ui/refugio/dm-sans.woff2"));
  });

  test("each variant is self-contained and keeps the editor's chrome out", () => {
    for (const css of Object.values(appUiStyles)) {
      expect(css).toContain("--ds-accent");
      expect(css).toContain(".ui-list-item");
      expect(css).not.toContain(".account-sidebar");
      expect(css).not.toContain("[data-ds=");
      expect(css).not.toContain(".ui-dialog");
    }
    expect(appUiStyles.clean).toContain("--ds-bw: 1px");
    expect(styleTemplate(appUiStyles.clean, { designSystem: "refugio" })).toContain("--ds-sky: #fff1c7");
    expect(appUiStyles.clean.length).toBeLessThan(40_000);
  });

  test("styles are local and each design keeps the app-specific rules", () => {
    const base = appUiStyles.clean + ".app { display: grid; }";
    for (const { designSystem, accent } of designGuide.choices) {
      const css = styleTemplate(base, { designSystem });
      expect(css).toStartWith(`/* Konae design: ${designSystem} `);
      expect(css).toContain(`--ds-accent: ${accent};`);
      expect(css).toContain(".app { display: grid; }");
      expect(css).toContain(".ui-button {\n  display: inline-flex;");
      expect(css).toContain(".ui-input, .ui-select, .ui-textarea {");
      expect(css).not.toContain("@import");
    }
  });

  test("validates accent and chooses a readable foreground", () => {
    expect(accentForeground("#ff5326")).toBe("#000");
    expect(accentForeground("#5e56cf")).toBe("#fff");
    expect(accentForeground("#757575")).toBe("#fff");
    expect(accentForeground("#767676")).toBe("#000");
    expect(() => styleTemplate("", { accent: "#123;}" })).toThrow("#RRGGBB");
    expect(() => styleTemplate("", { designSystem: "constructor" })).toThrow("design system");
  });

  test("every template ships the design system and speaks its classes", () => {
    for (const { id } of templateChoices) {
      const project = applyTemplate({ ...cloneStarter(), id: "app_ds_test", name: "Test", slug: "test" }, id);
      const html = project.files["index.html"]!;
      expect(project.files["styles.css"]).toContain(appUiStyles.clean);
      expect(html).toContain("ui-");
      expect(html).not.toMatch(/class="(app-shell|notes-shell|card|primary|quiet|rows|section-label|eyebrow|intro)"/);
    }
  });
});
