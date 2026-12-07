import { constants } from "node:fs";
import { lstat, open, readdir, writeFile } from "node:fs/promises";
import path from "node:path";
import { FUNCTIONS_ABI, canonicalServerOutput, parseFunctionSources, serverFolderEntries, validateFunctions, validateFunctionSources, validateServerArtifact, withCronModules, type FunctionsManifest } from "../src/kernel/functions";
import type { AppSettings, FolderEntry } from "../src/lib/app-folder";
import { ARTIFACT_BYTES } from "../src/lib/size";
import { textFiles, utf8Text, type SourceFiles } from "../src/lib/source-files";
import type { StaticArtifact } from "../src/lib/static-artifact.js";

export function buildDeclarations(source: SourceFiles, settings?: AppSettings) {
  const files = textFiles(source);
  const functions = parseFunctionSources(files["functions.json"], files["crons.json"]);
  const actions = JSON.parse(files["actions.json"] ?? '{"actions":{}}').actions ?? {};
  const context = { files: Object.keys(files), actions, modules: withCronModules(functions, settings?.modules, actions) };
  if (functions) {
    validateFunctionSources(functions, files);
    validateFunctions(functions, context);
  }
  return { functions, context };
}

async function outputTree(root: string, tree: "dist" | "server") {
  const directory = path.join(root, tree);
  const info = await lstat(directory).catch((error: NodeJS.ErrnoException) => {
    if (error.code !== "ENOENT") throw error;
  });
  const result = new Map<string, Uint8Array>();
  if (!info) return result;
  if (!info.isDirectory()) throw Error(`${tree}/ must be a directory of regular files.`);
  const byteLimit = tree === "dist" ? ARTIFACT_BYTES : 8 * 1024 * 1024 + 262144;
  let bytes = 0;
  let nodes = 0;
  async function visit(prefix: string) {
    for (const entry of await readdir(path.join(directory, prefix), { withFileTypes: true })) {
      const file = prefix + entry.name;
      if (++nodes > 10000 || /[\\:\x00-\x1f\x7f]/.test(file) || entry.name === "." || entry.name === "..") throw Error(`Invalid output path in ${tree}/.`);
      if (entry.isDirectory() && tree === "dist") {
        await visit(file + "/");
        continue;
      }
      if (!entry.isFile()) throw Error(`${tree}/${file} must be a regular file.`);
      if (result.size >= 1000) throw Error(`${tree}/ holds too many files.`);
      const handle = await open(path.join(directory, file), constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
      try {
        const stat = await handle.stat();
        const limit = tree === "dist" ? byteLimit : file === "manifest.json" ? 262144 : 1048576;
        if (!stat.isFile() || stat.nlink !== 1 || stat.size > limit || stat.size > byteLimit - bytes) {
          throw Error(`Invalid or oversized output ${tree}/${file}.`);
        }
        const data = await handle.readFile();
        if (data.length !== stat.size) throw Error(`${tree}/${file} changed during collection.`);
        bytes += data.length;
        result.set(file, data);
      } finally { await handle.close(); }
    }
  }
  await visit("");
  return result;
}

function readServer(files: Map<string, Uint8Array>, functions: FunctionsManifest | undefined) {
  const bundles: [string, string][] = [];
  for (const [file, bytes] of files) {
    if (file === "manifest.json") continue;
    if (!file.endsWith(".mjs")) throw Error("Server directory contains a missing or undeclared file.");
    const bundle = utf8Text(bytes);
    if (bundle === null) throw Error(`server/${file} must contain UTF-8 ESM.`);
    bundles.push([file.slice(0, -4), bundle]);
  }
  if (!files.size) return validateServerArtifact(functions, undefined);
  return validateServerArtifact(functions, { version: 1, abi: FUNCTIONS_ABI, manifest: functions, bundles: Object.fromEntries(bundles) });
}

export async function finishRecipeServer(root: string, functions: FunctionsManifest | undefined) {
  const files = await outputTree(root, "server");
  const artifact = readServer(files, functions);
  if (!artifact || files.has("manifest.json")) return;
  const manifest = (await serverFolderEntries(artifact)).find(entry => entry.path === "server/manifest.json")!;
  await writeFile(path.join(root, manifest.path), manifest.contents, { flag: "wx" });
}

export async function collectBuildPages(root: string, source: SourceFiles) {
  const entries: FolderEntry[] = [];
  const dist = await outputTree(root, "dist");
  if (!dist.get("index.html")?.length) throw Error("The build wrote no dist/index.html.");
  const files: [string, string][] = [];
  const encodings: [string, "base64"][] = [];
  for (const [file, bytes] of dist) {
    if (/^(?:_konae|server|functions|\.konae|oauth|\.well-known)(?:\/|$)/.test(file) || file === "mcp"
      || ((file === "search.json" || file === "crons.json") && Object.hasOwn(source.files, file))) throw Error("Invalid or reserved artifact path.");
    const text = utf8Text(bytes);
    if (text === null) encodings.push([file, "base64"]);
    files.push([file, text ?? Buffer.from(bytes).toString("base64")]);
    entries.push({ path: "dist/" + file, contents: bytes });
  }
  const artifact: StaticArtifact = {
    version: 1, entrypoint: "index.html", files: Object.fromEntries(files),
    ...(encodings.length ? { encodings: Object.fromEntries(encodings) } : {}),
  };
  return { entries, artifact };
}

export async function collectBuildOutputs(root: string, source: SourceFiles, settings?: AppSettings) {
  const { functions, context } = buildDeclarations(source, settings);
  const { entries, artifact } = await collectBuildPages(root, source);
  if (functions) validateFunctions(functions, { ...context, staticPaths: Object.keys(artifact.files) });
  const server = await outputTree(root, "server");
  const verified = await canonicalServerOutput(Object.fromEntries(server), functions);
  if (verified) server.set("manifest.json", new TextEncoder().encode(verified.manifest));
  for (const [file, contents] of server) entries.push({ path: "server/" + file, contents });
  return { artifact, serverArtifact: verified?.artifact, entries };
}
