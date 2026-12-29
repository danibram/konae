import { $ } from "bun";
import { mkdtemp, realpath, rm } from "node:fs/promises";
import { availableParallelism, homedir, tmpdir, totalmem } from "node:os";
import path from "node:path";

const cache = path.resolve(process.env.KONAE_CACHE_DIR ?? path.join(process.env.XDG_CACHE_HOME ?? path.join(homedir(), ".cache"), "konae"));
const env: NodeJS.ProcessEnv = { ...process.env, KONAE_CACHE_DIR: cache };
const directory = await mkdtemp(path.join(tmpdir(), "konae-test-guest-"));
try {
  const nodePath = Bun.which("node");
  if (!nodePath || !Bun.which("npm") || await realpath(nodePath) === process.execPath) {
    const platform = `${process.platform}-${process.arch}`;
    const node = platform === "darwin-arm64" ? "node-bin-darwin-arm64" : `node-${platform}`;
    await Bun.write(path.join(directory, "package.json"), "{}");
    await $`${process.execPath} add --ignore-scripts ${node + "@22.24.0"} npm@10.9.4`.cwd(directory);
    env.PATH = path.join(directory, "node_modules/.bin") + path.delimiter + process.env.PATH;
  }
  const bun = [process.execPath, "x", "bun@1.5.0"];
  const cli = path.join(directory, "konae");
  await $`KONAE_BINARY_OUTFILE=${cli} ${bun} scripts/build-konae-binary.ts`.env(env);
  const { imageDigest, tools } = await $`${cli} build-profile --verify-toolchain`.env(env).json();
  const resource = (digest: string) => path.join(cache, "toolchain", digest);
  const guestEnv = {
    ...env,
    KONAE_TEST_COMPILED_CLI: cli,
    KONAE_TEST_RELEASE_CLI: cli,
    KONAE_TEST_NPM_DISTRO: resource(imageDigest),
    KONAE_TEST_NPM_TOOLS: resource(tools.npmTools),
    KONAE_TEST_BUN: resource(tools.bun),
  };
  // Seed Bun's longest-first scheduling with approximate durations in milliseconds.
  const files = {
    "scripts/guest-build-cli.test.ts": 135000,
    "scripts/build-local.test.ts": 125000,
    "scripts/guest-generated.test.ts": 81000,
    "scripts/guest-npm.test.ts": 80000,
    "scripts/guest-lock.test.ts": 31000,
    "scripts/guest-bun.test.ts": 3000,
  };
  const timings = path.join(directory, "timings.json");
  await Bun.write(timings, JSON.stringify({ version: 1, files }));
  const cpus = availableParallelism();
  const memoryGiB = totalmem() / 1024 ** 3;
  const workers = cpus < 8 || memoryGiB < 8 ? 1 : cpus < 12 || memoryGiB < 16 ? 2 : 3;
  const result = await $`${bun} test --parallel=${workers} --timings=${timings} ${Object.keys(files)}`.env(guestEnv).nothrow();
  process.exitCode = result.exitCode;
} finally {
  await rm(directory, { force: true, recursive: true });
}
