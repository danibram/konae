import { existsSync } from "node:fs";
import { cp, mkdir, mkdtemp, rm, writeFile } from "node:fs/promises";
import { createHash } from "node:crypto";
import { tmpdir } from "node:os";
import path from "node:path";
import { checkPackageManifest } from "../src/lib/portable-package";
import { SETTINGS_FILE, type AppSettings, type FolderEntry } from "../src/lib/app-folder";
import { sourceContents } from "../src/lib/source-files";
import { sourceDigest } from "../src/deployments/source-digest";
import { extractVerifiedPulledData, readPulled } from "./pull";
import { readSourceTree, type SourceTree } from "./source-tree";
import { writeBuildEntries } from "./standard-build";

export type RehearsalEvidence = { snapshotId: string; candidateSourceDigest: string; sourceBaselineDigest: string | null; sourceBaselineRevision: number | null; snapshotDigest: string; packageId: string };

type KernelProcess = { binary: string; env: Record<string, string | undefined> };

export function observeLocalKernel(kernel: KernelProcess, reportError?: (text: string) => void) {
  const server = Bun.spawn([kernel.binary], { env: kernel.env, stdout: "pipe", stderr: "pipe" });
  let output = "";
  const collect = async (stream: ReadableStream<Uint8Array>, report?: (text: string) => void) => {
    const decoder = new TextDecoder();
    for await (const chunk of stream) {
      const text = decoder.decode(chunk, { stream: reportError !== undefined });
      output += text;
      report?.(text);
    }
  };
  const stdout = collect(server.stdout);
  const stderr = collect(server.stderr, reportError);
  const listening = () => /listening on/.test(output);
  const waitForStart = async (canWait: () => boolean) => {
    while (canWait() && !listening() && server.exitCode === null) await Bun.sleep(100);
    return { output, listening: listening() };
  };
  return { server, waitForStart, drain: () => Promise.all([stdout, stderr]) };
}

export async function bootLocalKernel(kernel: KernelProcess) {
  const { server, waitForStart, drain } = observeLocalKernel({ ...kernel, env: { ...kernel.env, KONAE_KERNEL_PORT: "0" } });
  try {
    let attempts = 0;
    const { output, listening } = await waitForStart(() => attempts++ < 150);
    if (!listening || !/Serving .+ at /.test(output)) throw Error(`The scratch Kernel did not serve the candidate app.
${output.trim()}`);
  } finally {
    server.kill();
    await server.exited;
    await drain();
  }
}

export async function importWithLocalKernel(kernel: KernelProcess & { run(args: string[]): Promise<string> }, snapshot: string, confirmation?: string) {
  await bootLocalKernel(kernel);
  return kernel.run(["import", snapshot, ...(confirmation ? ["--confirm-schema", confirmation] : [])]);
}

export async function rehearsePulledSnapshot(
  root: string, settings: AppSettings, importSnapshot: (appFolder: string, snapshotFolder: string) => Promise<unknown>,
  candidate?: { source: SourceTree; entries: FolderEntry[] },
): Promise<RehearsalEvidence> {
  const pulled = await readPulled(root);
  if (!pulled) throw Error("Run konae pull before rehearse so the exact published snapshot is available.");
  const scratch = await mkdtemp(path.join(tmpdir(), "konae-rehearsal-"));
  try {
    if (candidate) {
      for (const directory of candidate.source.directories) await mkdir(path.join(scratch, "app", directory), { recursive: true });
      await writeBuildEntries(scratch, [
        ...Object.keys(candidate.source.files).map(file => ({ path: `app/${file}`, contents: sourceContents(candidate.source, file) })),
        ...candidate.entries,
      ]);
    } else {
      await cp(path.join(root, "app"), path.join(scratch, "app"), { recursive: true });
      await cp(path.join(root, "dist"), path.join(scratch, "dist"), { recursive: true });
      if (existsSync(path.join(root, "server"))) await cp(path.join(root, "server"), path.join(scratch, "server"), { recursive: true });
    }
    await writeFile(path.join(scratch, SETTINGS_FILE), `${JSON.stringify(settings, null, 2)}\n`);
    const manifest = checkPackageManifest(pulled.manifest);
    const snapshot = path.join(scratch, "snapshot");
    await extractVerifiedPulledData(root, snapshot, pulled);
    const snapshotComponents = manifest.contents.map(({ name, sha256, size }) => `${name}:${sha256}:${size}`);
    const candidateSourceDigest = await sourceDigest(candidate?.source ?? await readSourceTree(path.join(scratch, "app"), undefined, { includeAll: true }));
    const sourceBaseline = pulled.sourceBaseline;
    const sourceBaselineDigest = sourceBaseline?.sourceDigest ?? pulled.sourceDigest ?? null;
    const sourceBaselineRevision = sourceBaseline?.sourcesRevision ?? pulled.sourcesRevision ?? null;
    const snapshotDigest = createHash("sha256").update(`${manifest.packageId}\n${snapshotComponents.sort().join("\n")}`).digest("hex");
    await importSnapshot(scratch, snapshot);
    return { snapshotId: pulled.snapshotId ?? manifest.packageId, packageId: manifest.packageId, candidateSourceDigest, sourceBaselineDigest, sourceBaselineRevision, snapshotDigest };
  } finally {
    await rm(scratch, { recursive: true, force: true });
  }
}
