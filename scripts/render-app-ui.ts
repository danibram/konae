import { cp, writeFile } from "node:fs/promises";
import path from "node:path";
import { renderAppUi, renderAuthTheme, renderBundles, renderSqlDemo } from "./app-ui-render";

const root = path.resolve(import.meta.dir, "..");
const file = "src/lib/templates/app-ui.generated.ts";
await writeFile(path.join(root, file), renderAppUi());
console.log(`wrote ${file}`);

await writeFile(path.join(root, "kernel-rs/kernel/src/own-page/theme.generated.css"), renderAuthTheme());
const { site, clean, refugio } = renderBundles();
await writeFile(path.join(root, "examples/site/styles.css"), site);
await cp(path.join(root, "src/ui/refugio"), path.join(root, "examples/site/public/refugio"), { recursive: true });
await writeFile(path.join(root, "examples/invitation/styles.css"), clean + refugio);
for (const asset of ["dm-sans.woff2", "dm-sans.LICENSE", "bricolage-grotesque-latin-wght-normal.woff2", "bricolage.LICENSE"]) {
  const source = path.join(root, "src/ui/refugio", asset);
  await cp(source, path.join(root, "examples/invitation/public/refugio", asset));
  if (asset.startsWith("dm-sans")) await cp(source, path.join(root, "kernel-rs/kernel/src/own-page", asset));
}
const sqlDemo = "examples/site/public/sql-demo.generated.mjs";
await writeFile(path.join(root, sqlDemo), await renderSqlDemo());
console.log(`wrote ${sqlDemo}`);
