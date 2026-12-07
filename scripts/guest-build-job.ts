import path from "node:path";
import { readFile, writeFile } from "node:fs/promises";
import { homedir } from "node:os";
import { prepareNpmCache, offlineInstallScript, editGuestDependencies } from "./guest-npm";
import { runGuest, GuestExit } from "./guest-exec";
import { loadToolchain } from "./guest-toolchain";

export type GuestDependencyRoot = { dir: "." | "app"; manifest: string; lock?: string };
export type DependencyEdit = { root: "app" | "app/build"; package: string; version: string };
export type GuestJob = {
  roots: GuestDependencyRoot[];
  offline: boolean;
  standard: boolean;
  edit?: DependencyEdit;
};

export async function executeGuestJob(scratch: string) {
  const request: GuestJob = JSON.parse(await readFile(path.join(scratch, "request.json"), "utf8"));
  const controller = new AbortController();
  const signal = controller.signal;
  const stop = () => controller.abort();
  process.once("disconnect", stop);
  const phase = (name: string) => process.send?.({ phase: name });
  try {
    phase("dependencies");
    const toolchain = await loadToolchain({ offline: request.offline || process.env.KONAE_BUILD_TOOLCHAIN_OFFLINE === "1", signal });
    const cacheDir = process.env.KONAE_BUILD_CACHE_DIR ?? path.join(process.env.XDG_CACHE_HOME ?? path.join(homedir(), ".cache"), "konae/npm");
    const common = { roots: request.roots, toolchain, offline: request.offline, cacheDir, signal, runGuest };
    if (request.edit) {
      const result = await editGuestDependencies({ ...common, edit: request.edit });
      await writeFile(path.join(scratch, "edit.json"), JSON.stringify(result));
      return;
    }
    const cache = await prepareNpmCache(common);
    const inputs: Record<string, Uint8Array> = {
      "tools.tgz": toolchain.tools, "recipe.mjs": toolchain.recipe, "source.tar": await readFile(path.join(scratch, "source.tar")),
    };
    if (cache) inputs["cache.tar.gz"] = cache;
    phase("build");
    const command = `
cd /tmp/work
mkdir -p app
tar xf /inputs/source.tar
node --input-type=commonjs -e 'const fs = require("node:fs"); for (const dir of require("./konae.json").directories) fs.mkdirSync("app/" + dir, { recursive: true });'
${cache ? "tar xzf /inputs/cache.tar.gz -C /tmp/npm-cache" : ""}
${offlineInstallScript(request.roots)}
cp /inputs/recipe.mjs /tmp/tools/recipe.mjs
node /tmp/tools/recipe.mjs ${request.standard ? "--standard" : ""}
`;
    const archive = await runGuest({ distro: toolchain.distro, inputs, command, signal, interactive: true, capture: "/tmp/artifacts.tar", maxCaptureBytes: 32 * 1024 * 1024 });
    if (!archive) throw Error("The guest returned no output archive.");
    await writeFile(path.join(scratch, "outputs.tar"), archive, { flag: "wx" });
  } catch (error) {
    await writeFile(path.join(scratch, "error.json"), JSON.stringify({
      message: error instanceof Error ? error.message : String(error),
      ...(error instanceof GuestExit ? { exitCode: error.exitCode, signal: error.signal } : {}),
    }));
    process.exitCode = 1;
  } finally {
    process.removeListener("disconnect", stop);
  }
}
