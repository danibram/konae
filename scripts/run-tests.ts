import { availableParallelism, totalmem } from "node:os";
import { localTestWorkers } from "./local-test-workers";
import { integrationGroups, otherGroups } from "./test-groups";

export const parallel = availableParallelism() >= 8 && totalmem() >= 16 * 1024 ** 3;

// Port overrides can put suites from different groups on the same address.
const customPorts = Object.keys(process.env).some(name => /^KONAE_.*_PORT$/.test(name));
export const splitIntegrations = parallel && !customPorts;

function run(args: string[], env = process.env) {
  return Bun.spawn([process.execPath, "test", "--timeout", "30000", ...args], {
    env, stdin: "inherit", stdout: "inherit", stderr: "inherit",
  }).exited;
}

async function runGroups() {
  const integrations = integrationGroups(splitIntegrations);

  const { buildKernel, kernelBinary } = await import("../examples/replay-support");
  await buildKernel();
  const env = { ...process.env, KONAE_TEST_BUILT_KERNEL: kernelBinary };
  return Promise.all([...otherGroups(parallel), ...integrations].map(group => run(group, env)));
}

if (import.meta.main) {
  const args = Bun.argv.slice(2);
  if (args.length || localTestWorkers === 1) {
    process.exitCode = await run(args);
  } else {
    const results = await runGroups();
    process.exitCode = results.find(code => code !== 0) ?? 0;
  }
}
