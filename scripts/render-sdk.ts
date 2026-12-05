import { readFile, writeFile } from "node:fs/promises";
import path from "node:path";
import { functionAwaitSection, renderAll, renderFunctionAwaitSection } from "../src/sdk/render";

const root = path.resolve(import.meta.dir, "..");
for (const [file, contents] of Object.entries(renderAll())) {
  await writeFile(path.join(root, file), contents);
  console.log(`wrote ${file}`);
}

const functionsPath = path.join(root, "docs/functions.md");
const functionsGuide = await readFile(functionsPath, "utf8");
if (!functionAwaitSection.test(functionsGuide)) throw Error("The Functions guide has no await contract section.");
await writeFile(functionsPath, functionsGuide.replace(functionAwaitSection, () => renderFunctionAwaitSection()));
console.log("wrote docs/functions.md");
