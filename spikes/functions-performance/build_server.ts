// Rebuild an app folder's server/ with the server half of buildLocal (scripts/konae.ts), without npm run build or dist/.
import { readFile, rm, mkdir, writeFile } from "node:fs/promises";
import { join, dirname } from "node:path";

const checkout = "/private/tmp/konae-fn-measure";
const { bundleFunctions } = await import(join(checkout, "src/lib/local-builder.js"));
const { parseFunctionSources, validateServerArtifact, serverFolderEntries } = await import(join(checkout, "src/kernel/functions.ts"));
const { generateActionContract } = await import(join(checkout, "src/lib/action-contract.ts"));
const { actionsModuleBody } = await import(join(checkout, "src/sdk/functions.ts"));

const [folder, outFolder = folder, mode = "production"] = process.argv.slice(2);
const app = join(folder, "app");
const read = (file: string) => readFile(join(app, file), "utf8").catch(() => undefined);
const functions = parseFunctionSources(await read("functions.json"), await read("crons.json"));
const contract = generateActionContract({ actionsSource: (await read("actions.json")) ?? '{"version":1,"actions":{}}', schemaSource: (await read("schema.sql")) ?? "" }).contract;
const artifact = await bundleFunctions(app, functions, contract, mode === "development", actionsModuleBody());
validateServerArtifact(functions, artifact);
await rm(join(outFolder, "server"), { recursive: true, force: true });
for (const entry of await serverFolderEntries(artifact)) {
  await mkdir(dirname(join(outFolder, entry.path)), { recursive: true });
  await writeFile(join(outFolder, entry.path), entry.contents);
}
console.log(JSON.parse(await readFile(join(outFolder, "server/manifest.json"), "utf8")).hashes);
