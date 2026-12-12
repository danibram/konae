import { writeFile } from "node:fs/promises";
import path from "node:path";
import { renderAppUi, renderBundles, renderSqlDemo } from "./app-ui-render";

const root = path.resolve(import.meta.dir, "..");
const file = "src/lib/templates/app-ui.generated.ts";
await writeFile(path.join(root, file), renderAppUi());
console.log(`wrote ${file}`);

const home = "examples/site/styles.css";
await writeFile(path.join(root, home), renderBundles().brutal);
console.log(`wrote ${home}`);
const sqlDemo = "examples/site/public/sql-demo.generated.mjs";
await writeFile(path.join(root, sqlDemo), await renderSqlDemo());
console.log(`wrote ${sqlDemo}`);
