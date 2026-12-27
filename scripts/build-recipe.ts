import { ignoreMissingFile } from "./optional-file";
import { createHash } from "node:crypto";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { generatedBuildCommand, generatedBuildScript, type FolderEntry } from "../src/lib/app-folder";
import { buildProjectEntries, parseBuildProject, requireStandardRecipe } from "../src/lib/build-project";
import { sourceContents, type SourceFiles } from "../src/lib/source-files";

type RootPackage = {
  scripts?: Record<string, string>;
  dependencies?: Record<string, string>;
  devDependencies?: Record<string, string>;
  optionalDependencies?: Record<string, string>;
  peerDependencies?: Record<string, string>;
};
type RootRecipe = "standard" | "generated" | "legacy";
type Producers = { pages: "konae" | "recipe"; server: "konae" | "recipe"; types: "konae" | "recipe" };
type Recipe =
  | { kind: RootRecipe; producers: Producers; projection: FolderEntry[] }
  | { kind: "declared"; version: 1 | 2; producers: Producers; projection: FolderEntry[]; nativeInstall: boolean };

// SHA-256 of scripts/build.mjs emitted by tagged versions, from source and by the packaged CLI.
const earliestWrappers = new Set([
  "7345e9474587a3059ecbb63ca08d3af0865b730f5b0e687c4b653e6a6efca612", // v0.12.0 to v0.12.1
  "f0abd6548cb22648023628ab914ae0a126010065607986e52e35b22b2cfba7f8", // v0.13.0 to v0.14.4
  "c8296fca841252d2baeeab735392f13ff5892376da0853e5fb812114b2264e68", // v0.15.0
  "f12f8c0b4696f7536b7a5314a83c821039251b692c90dcd3c95affe5d1b7c9f2", // v0.16.0 to v0.17.1
  "0007b669d200b7e9d8a61e29972d611c3cddcb817fafd380b10f05f41624e0e1", // v0.16.0 and v0.17.0
  "f45ae8d5aeb1e835a207803864f9504afa9e80b3f39021b512a2ffcf3c6720a7",
  "5afcc94c3072fb3f8805228fb42fbfae6dd9b9a6b763ba6ac62ea92f0ed7b7aa", // v0.15.0
  "5523bc9f0555d3074c9999000861f9e09af58ecbc7c916871bed71511866b3a6",
  "5aabd8141896bc9a1551ce54bbfc4f5f1336623b61833fea283a3c52436bd64a", // v0.13.0 to v0.14.4
  "9cf17852573263a4d0dc5713cb58bf3ea28ebab292e04ed51112276b5debea2f",
  "5f0ac84430ab263061d77a69db39db56b3145219c1b01a62c8c878107fd98b8d", // v0.11.0 to v0.12.1
  "4328c855fcf261545b54845d66445af06ae58c68bae58a7978dddad38fff4519",
  "288d974a051b6c9b4404e7e75cc0e10117ee7ebde2682fb74675e944c8868a8d", // v0.9.0 and v0.10.0
  "837c3ac34e1fe262994466572738dbf507bc63ffebc29fb6fea1fe2ea05028d6", // v0.8.0
  "f2a67c881262818cf390ad01b704e49ab5232f4e8c546af78db20cec80351b16", // v0.6.0 and v0.7.0
]);

// When a change alters the generated script, add its new digest here and keep the others.
const releasedWrappers = new Set([
  "c22963f931e8f3c8ceab560e6c168ee79cd98e2f0376b85f3d1376e76b9c2965", // v0.18.2
  "a0c879eeff01db3e755f83cce8797ee26c6d183e8830fd1befe363f8ec69c7df", // v0.19.0 to v0.21.0
  "3d07977e37c0dad20dc039f0ba5985a7c4fa32587d7db9ab25fb27249e79572f", // v0.22.0
  "6eeaea15dda3dd546fc7a300101bc9c6faeeac67398cbf4e5cd7b67b32b36549", // v0.23.0 to v0.25.1
  "2aea3869c14e04a52d785d59c3e1af1a11386f281ceb199c586e8d4596f00b6d", // v0.26.0 to v0.27.0
  "2af53edbb041af3e76611bc1570acb4d91a270be8c970c28238db0ef1604a42e", // v0.28.0
  "c01cc23480ba62bb86acba7cde58e6e0a869eb8ecfc6f8881eaa3c2e4587f448", // v0.29.1 to v0.30.3
  "4793ff193437c9ef0baca9be5f4bed4cf3779da24cf04ddbc1971b2796fa0a96", // v0.31.0
  "727b6c1b36ba144031b71f48b730b837987c56d458e391558d59e9b576f30527", // after v0.31.0
  "9d53938293d437750b7fdb145700730c63b3a3348fa832d6b6eea1871506e4ef",
  "3269c785d5ad8d680eb1e590741334d313d2dd4a0a83bb4c7f5ba2faee6716d9",
  "1ec39b8ffc89e064de79a3573c65d5269235f4f81f999bbc1236f8738aa6273e",
  "9e16a0dab0a53f31373a820e2d0356893ad11403bb4b74edfaf56965000d3bf0",
  "9a347bf722426dd369c20a91e3ba8df640f895083c4f2d18fea5ef776694e787",
  "591a63927772dad9474b04a570e95a019aef1648a5dffd656f00465f465fea03",
  "00e499cc22ec5f280024b122911eae268a0ac9705da01cf2db54b7d7e849795e",
  "18fce8eee1090ba90d5132caaa6a3d744ae7c8efca0efcb1e6dfdb6b9f755c0c",
  "a83ef3485dcb3933c4a88d1e8dd3aaa374979ed14800bf2b5a67e5f323e2d27c",
  "2477d0950809ed0247b3341355cf502170ad1395ef7ff198e63f721930b6eb16",
  "57fe05878bac474e1511b48dec80cf843025ca3521b0e0692e6b28e873f5f1b1",
  "ac23b8ffe1ddf4374033d4ee2031a6a82ce6fdc5b1e9d5c12df77174d0dd394d",
  "cf61d49306e95fe3b192ba73ab33ba06fd1e06bf282b27c1e6393c348765dada",
  "eb0f923447918e8d62655323be55d135cd5d59bf295e26a78df760b9669a8d47",
  "1bc250bd8471769aeac8c495e5ead223523ca3b8844f3ed56e7b7b939bcb6736",
  "557479ecd0861216fedbb73cd1222c32fedd426c4286ed73aeee6c4a5b372a53",
  "81abfcf17ce291c704d5aac67c6bfa3d9aa4ed515b0055d6ca0af6f69c68d2e1",
  "5c88f1d8d392e80549ca3aab88dcfcb0d8d761531c7d6a8d5e9ac63e108ef48b",
  "bda7f5435dad546ec2e73313490d6faa022b358f6d6a0be5c0697abc8be83008",
  "e20e85bfe7d954b043543d01e23cf2647de7505ae7f5abb1e5f0ceca23e3bbd0"]);

const wrapperDigest = (script: string) => createHash("sha256").update(script).digest("hex");

export const isReleasedWrapper = (script: string) => releasedWrappers.has(wrapperDigest(script));

function isGeneratedWrapper(source: FolderEntry["contents"] | undefined, includeLegacy = false) {
  if (typeof source !== "string") return false;
  const text = source.replaceAll("\r\n", "\n");
  if (text === generatedBuildScript()) return true;
  const digest = wrapperDigest(text);
  return releasedWrappers.has(digest) || includeLegacy && earliestWrappers.has(digest);
}

export async function readJson<T>(file: string): Promise<T | undefined> {
  const contents = await readFile(file, "utf8").catch(ignoreMissingFile);
  return contents === undefined ? undefined : JSON.parse(contents);
}

async function rootRecipe(root: string): Promise<{ kind: RootRecipe; wrapper?: boolean }> {
  const { scripts } = await readJson<RootPackage>(path.join(root, "package.json")) ?? {};
  if (!scripts?.build) return { kind: "standard" };
  if (scripts.build !== generatedBuildCommand) return { kind: "legacy" };
  const hasHooks = Boolean(scripts.prebuild || scripts.postbuild);
  const script = await readFile(path.join(root, "scripts/build.mjs"), "utf8").catch(ignoreMissingFile);
  const wrapper = isGeneratedWrapper(script, true);
  return wrapper && !hasHooks ? { kind: "generated" } : { kind: "legacy", wrapper };
}

export async function resolveBuildRecipe(root: string, source: SourceFiles, options: {
  standard?: boolean; snapshot?: boolean; allowLegacy?: boolean;
}): Promise<Recipe> {
  if (options.standard) requireStandardRecipe(source);
  const declaration = parseBuildProject(source);
  if (!declaration) {
    const { kind, wrapper } = options.standard || options.snapshot ? { kind: "standard" as const } : await rootRecipe(root);
    if (kind === "legacy" && options.allowLegacy === false) {
      throw Error("This folder has a custom root build script. Move its package.json, package-lock.json and build files to app/build/ and list them in app/build.json, or run konae dev for native development.");
    }
    return {
      kind,
      producers: { pages: kind === "legacy" ? "recipe" : "konae", server: wrapper ? "recipe" : "konae", types: wrapper ? "recipe" : "konae" },
      projection: [] };
  }
  const projection = buildProjectEntries(source, declaration);
  const pkg: RootPackage = JSON.parse(source.files["build/package.json"]);
  const authored = projection.find(entry => entry.path === "scripts/build.mjs");
  const wrapper = pkg.scripts?.build === generatedBuildCommand
    && (!authored || isGeneratedWrapper(authored.contents));
  const nativeInstall = [pkg.dependencies, pkg.devDependencies, pkg.optionalDependencies, pkg.peerDependencies]
    .some(dependencies => dependencies && Object.keys(dependencies).length);
  return {
    kind: "declared", version: declaration.version, projection, nativeInstall,
    producers: { pages: "recipe", server: wrapper || declaration.version === 2 ? "recipe" : "konae", types: wrapper ? "recipe" : "konae" },
  };
}

export function buildDependencyRoots(source: SourceFiles, projection: readonly FolderEntry[]) {
  const app = (path: string) => Object.hasOwn(source.files, path) ? sourceContents(source, path) : undefined;
  const root = (path: string) => projection.find(entry => entry.path === path)?.contents;
  const inputs = [
    { dir: "app" as const, manifest: app("package.json"), lock: app("package-lock.json") },
    { dir: "." as const, manifest: root("package.json"), lock: root("package-lock.json") }];
  return inputs.flatMap(({ dir, manifest, lock }) => {
    if (manifest === undefined && lock === undefined) return [];
    if (typeof manifest !== "string" || (lock !== undefined && typeof lock !== "string")) {
      throw Error(`The npm manifest and lock for ${dir} must be UTF-8 text with a package.json.`);
    }
    return [{ dir, manifest, lock }];
  });
}
