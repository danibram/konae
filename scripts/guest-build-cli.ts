import { mkdtemp, mkdir, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { inputDigest, type BuildProfile } from "../src/deployments/source-digest-identity";
import { sourceContents } from "../src/lib/source-files";
import { createTar, readTar } from "../src/lib/tar";
import { buildProfile } from "./guest-toolchain";
import { KERNEL_VERSION, type AppSettings } from "../src/lib/app-folder";
import { commitBuildGeneration } from "./build-generation";
import { collectBuildOutputs } from "./build-outputs";
import { BuildConsole } from "./guest-console";
import type { GuestJob } from "./guest-build-job";
import { buildDependencyRoots, resolveBuildRecipe } from "./build-recipe";
import { folderBuildCandidate } from "./folder-build-candidate";
import { readSourceTree } from "./source-tree";
import { requirePortableTypeConfig } from "./portable-type-config";

type Option = (name: string, fallback?: string) => string | undefined;

async function stage(root: string, scratch: string, standard: boolean, output: BuildConsole, edit: GuestJob["edit"]) {
  const settingsFile = await readFile(path.join(root, "konae.json"), "utf8").catch((error: unknown) => {
    if (!(error instanceof Error && "code" in error && error.code === "ENOENT")) throw error;
  });
  const localSettings: AppSettings = settingsFile === undefined ? {
    id: "local", name: path.basename(root), slug: "local", kernel: KERNEL_VERSION, visibility: "private", manifest: {},
  } : JSON.parse(settingsFile);
  const source = await readSourceTree(path.join(root, "app"), localSettings.sourceEncodings);
  const candidate = await folderBuildCandidate(root, source, localSettings);
  const { frozen, directories, manifest } = candidate;
  const settings: AppSettings = {
    id: localSettings.id, name: localSettings.name, slug: localSettings.slug, kernel: localSettings.kernel,
    visibility: localSettings.visibility, modules: localSettings.modules,
    manifest, sourceEncodings: source.encodings, directories: directories ?? [],
  };
  output.candidateDigest = frozen.candidateDigest;
  const profile: BuildProfile & { dependencyEdit?: GuestJob["edit"] } = {
    ...buildProfile, mode: edit ? "dependencies" : standard ? "standard" : "production", dependencyEdit: edit,
  };
  output.inputDigest = await inputDigest(frozen, profile);
  const recipe = await resolveBuildRecipe(root, source, { standard, allowLegacy: !!edit });
  if (!edit) await requirePortableTypeConfig(root, source);
  const sources = Object.keys(source.files).map(file => ({ path: `app/${file}`, contents: sourceContents(source, file) }));
  const files = [...sources, ...recipe.projection, { path: "konae.json", contents: JSON.stringify(settings) }];
  const roots = buildDependencyRoots(source, recipe.projection);
  if (!edit) await writeFile(path.join(scratch, "source.tar"), createTar(files));
  return { roots, source, settings, candidateDigest: candidate.candidateDigest, released: localSettings.released };
}

function editRequest(option: Option) {
  const root = option("root");
  const name = option("package");
  const version = option("version");
  if ((root !== "app" && root !== "app/build") || !name || !version) {
    throw Error("Pass --root app or app/build, --package <name> and --version <version>.");
  }
  return { root, package: name, version } satisfies GuestJob["edit"];
}

async function drain(stream: ReadableStream<Uint8Array>, receive: (text: string) => void) {
  const decoder = new TextDecoder();
  await stream.pipeTo(new WritableStream({ write(bytes) { receive(decoder.decode(bytes, { stream: true })); } }));
  receive(decoder.decode());
}

function useBuildProcess(scratch: string, output: BuildConsole, cancellation: AbortSignal) {
  const command = [process.execPath];
  if (process.argv[1]?.endsWith(".ts")) command.push(path.resolve(import.meta.dirname, "konae.ts"));
  const child = Bun.spawn([...command, "__guest-job", scratch], {
    stdin: "inherit", stdout: "pipe", stderr: "pipe",
    ipc(message) {
      if (message?.phase === "dependencies" || message?.phase === "build") output.phase(message.phase);
    },
  });
  const kill = () => child.kill("SIGKILL");
  cancellation.addEventListener("abort", kill, { once: true });
  if (cancellation.aborted) kill();
  return Promise.all([
    child.exited,
    drain(child.stdout, text => output.output("stdout", text)),
    drain(child.stderr, text => output.output("stderr", text)),
  ]).then(([code]) => code).finally(() => cancellation.removeEventListener("abort", kill));
}

async function readOutputs(scratch: string) {
  const entries = readTar(await readFile(path.join(scratch, "outputs.tar")));
  const destination = path.join(scratch, "artifacts");
  await mkdir(destination, { mode: 0o700 });
  for (const entry of entries) {
    if (!/^(dist|server)\//.test(entry.path) || /[\\:\x00-\x1f\x7f]/.test(entry.path)) throw Error("Invalid output path from the guest.");
    const file = path.join(destination, entry.path);
    await mkdir(path.dirname(file), { recursive: true });
    await writeFile(file, entry.contents, { flag: "wx" });
  }
  return destination;
}

export async function buildCommand(command: string, args: string[], option: Option) {
  const output = new BuildConsole(args.includes("--jsonl"));
  const controller = new AbortController();
  const interrupt = () => controller.abort("SIGINT");
  const terminate = () => controller.abort("SIGTERM");
  const deadline = AbortSignal.timeout(300_000);
  const cancellation = AbortSignal.any([controller.signal, deadline]);
  process.on("SIGINT", interrupt);
  process.on("SIGTERM", terminate);
  let scratch: string | undefined;
  let guestError: { message?: string; exitCode?: number | null; signal?: number | null } | undefined;
  try {
    const root = path.resolve(option("dir", process.cwd())!);
    const standard = args.includes("--standard");
    const edit = command === "dependencies-edit" ? editRequest(option) : undefined;
    scratch = await mkdtemp(path.join(tmpdir(), "konae-build-"));
    const { roots, settings, source, candidateDigest, released } = await stage(root, scratch, standard, output, edit);
    output.phase("queued");
    const request: GuestJob = { roots, offline: args.includes("--offline"), standard, edit };
    await writeFile(path.join(scratch, "request.json"), JSON.stringify(request), { flag: "wx" });
    cancellation.throwIfAborted();
    const code = await useBuildProcess(scratch, output, cancellation);
    cancellation.throwIfAborted();
    if (code !== 0) {
      const file = await readFile(path.join(scratch, "error.json"), "utf8").catch(() => undefined);
      if (file) guestError = JSON.parse(file);
      throw Error(guestError?.message ?? `The build runner exited with code ${code}.`);
    }
    output.phase("verification");
    if (edit) {
      const { manifest, lock } = JSON.parse(await readFile(path.join(scratch, "edit.json"), "utf8"));
      cancellation.throwIfAborted();
      const prefix = edit.root === "app" ? "" : "build/";
      output.result({ status: "succeeded", cause: "completed", exitCode: 0, dependencyDiff: { files: {
        [prefix + "package.json"]: manifest, [prefix + "package-lock.json"]: lock,
      } } });
    } else {
      const artifactRoot = await readOutputs(scratch);
      const { entries } = await collectBuildOutputs(artifactRoot, source, settings);
      cancellation.throwIfAborted();
      const { inventory, artifactDigest } = await commitBuildGeneration(root, entries, { candidateDigest, mode: "production" }, released, cancellation);
      output.result({ status: "succeeded", cause: "completed", exitCode: 0, inventory, artifactDigest });
    }
  } catch (error) {
    if (controller.signal.aborted) {
      output.result({ status: "cancelled", cause: "cancelled", signal: controller.signal.reason, exitCode: 130 });
      process.exitCode = 130;
    } else {
      const phase = output.phaseName;
      output.diagnostic(deadline.aborted ? "The build exceeded its 300 second deadline." : error instanceof Error ? error.message : String(error));
      output.result({
        status: "failed", cause: deadline.aborted ? "timeout" : guestError?.signal ? "signal" : phase === "admission" || phase === "verification" ? phase : "exit",
        exitCode: guestError?.exitCode ?? 1, signal: guestError?.signal ?? undefined,
      });
      process.exitCode = 1;
    }
  } finally {
    process.removeListener("SIGINT", interrupt);
    process.removeListener("SIGTERM", terminate);
    if (scratch) await rm(scratch, { recursive: true, force: true });
  }
}
