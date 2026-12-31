import { $ } from "bun";
import { mkdir, mkdtemp, rename, rm } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { buildKernel, kernelBinary } from "../examples/replay-support";
import { localTestWorkers } from "./local-test-workers";
import { copyFile, hostGroups } from "./test-groups";
import { parallel, splitIntegrations } from "./run-tests";

async function rustfsTools() {
  const installer = "tests/smoke/install-rustfs.sh";
  const digest = new Bun.CryptoHasher("sha256").update(await Bun.file(installer).arrayBuffer()).digest("hex");
  const cache = resolve(process.env.KONAE_CACHE_DIR ?? join(process.env.XDG_CACHE_HOME ?? join(homedir(), ".cache"), "konae"), "test-tools");
  const bin = join(cache, `${process.platform}-${process.arch}-${digest}`);
  const installed = () => ["rustfs", "mc"].every(tool => Bun.which(join(bin, tool)));
  if (!installed()) {
    await mkdir(cache, { recursive: true });
    const staging = await mkdtemp(join(cache, "install-"));
    try {
      await $`bash ${installer} ${staging}`;
      await rename(staging, bin).catch(error => { if (!installed()) throw error; });
    } finally {
      await rm(staging, { recursive: true, force: true });
    }
  }
  return bin;
}

async function together(tasks: (() => Promise<unknown>)[]) {
  if (localTestWorkers === 1) {
    for (const task of tasks) await task();
    return;
  }
  const results = await Promise.allSettled(tasks.map(task => task()));
  for (const result of results) if (result.status === "rejected") throw result.reason;
}

for (const tool of ["podman", "jq", "python3", "typst", "openssl", "curl"]) {
  if (!Bun.which(tool)) throw Error(`Install ${tool} to run test:all.`);
}
const machine = process.env.KONAE_TEST_MACHINE ?? "podman-machine-default";
const state = await $`podman machine inspect ${machine} --format '{{.State}}'`.text();
if (state.trim() !== "running") throw Error(`Start Podman with podman machine start ${machine}.`);

const reports = await mkdtemp(join(tmpdir(), "konae-all-"));
const report = (name: string) => join(reports, name + ".xml");
const reporter = (name: string) => ["--reporter=junit", "--reporter-outfile=" + report(name)];
const bun = process.execPath;
try {
  const bin = await rustfsTools();
  await together([
    async () => {
      await buildKernel();
      // Copy tests share listener ports with the host integrations in the next phase.
      await $`python3 tests/smoke/with-rustfs.py env KONAE_TEST_BUILT_KERNEL=${kernelBinary} ${bun} test --timeout 30000 ${reporter("copies")} ${"./" + copyFile}`
        .env({ ...process.env, PATH: bin + ":" + process.env.PATH });
    },
    async () => $`${bun} scripts/test-guest.ts ${reporter("guest")}`,
    async () => $`bash tests/managed-build/run.sh --release-only ${report("managed")}`,
  ]);
  const env = { ...process.env, KONAE_TEST_BUILT_KERNEL: kernelBinary };
  await together(hostGroups(parallel, splitIntegrations).map((args, index) => async () =>
    $`${bun} test --timeout 30000 ${reporter("host-" + index)} ${args}`.env(env)));
  await $`python3 scripts/check-test-reports.py ${reports}`;
} finally {
  await rm(reports, { recursive: true, force: true });
}
