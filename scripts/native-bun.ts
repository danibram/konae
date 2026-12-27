import path from "node:path";
import manifest from "./guest-toolchain.manifest.json";
import { bunTools } from "./guest-bun";
import { requirePortableTypeConfig } from "./portable-type-config";
import type { SourceTree } from "./source-tree";

/** The Bun that builds apps, in the guest and in `konae dev`. */
export const appBunVersion = /-(\d+\.\d+\.\d+)\.tgz$/.exec(manifest.bun.url)![1]!;

/** Builds with this process's Bun. The compiled CLI contains the version that the guest uses. */
export async function nativeBunTools(root: string, source: SourceTree) {
  if (Bun.semver.order(Bun.version, appBunVersion) < 0) {
    throw Error(`Konae builds apps with Bun ${appBunVersion}, and this is Bun ${Bun.version}. Run \`bun upgrade\` or use the compiled konae CLI.`);
  }
  let customRootConfig = false;
  const projects = await requirePortableTypeConfig(root, source, () => { customRootConfig = true; });
  const tools = bunTools(source, projects, path.resolve(root));
  // Only the TypeScript package reads a custom tsconfig.json from the folder's root.
  return customRootConfig ? { ...tools, checkTypesWithBun: undefined } : tools;
}
