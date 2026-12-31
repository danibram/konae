import { availableParallelism, totalmem } from "node:os";
import { localTestWorkers } from "./local-test-workers";
import { integrationGroups } from "./test-groups";

function run(args: string[], env = process.env) {
  return Bun.spawn([process.execPath, "test", "--timeout", "30000", ...args], {
    env, stdin: "inherit", stdout: "inherit", stderr: "inherit",
  }).exited;
}

async function integrations() {
  // Port overrides can put suites from different groups on the same address.
  const customPorts = Object.keys(process.env).some(name => /^KONAE_.*_PORT$/.test(name));
  if (availableParallelism() < 8 || totalmem() < 16 * 1024 ** 3 || customPorts) {
    return [await run(["./tests/"])];
  }

  const { buildKernel, kernelBinary } = await import("../examples/replay-support");
  await buildKernel();
  const env = { ...process.env, KONAE_TEST_BUILT_KERNEL: kernelBinary };
  return Promise.all(integrationGroups().map(group => run(group, env)));
}

const args = Bun.argv.slice(2);
if (args.length || localTestWorkers === 1) {
  process.exitCode = await run(args);
} else {
  const [rest, groups] = await Promise.all([
    run(["--path-ignore-patterns", "tests/**"]),
    integrations().catch(error => { console.error(error); return [1]; }),
  ]);
  process.exitCode = rest || groups.find(code => code !== 0) || 0;
}
