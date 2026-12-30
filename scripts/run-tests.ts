import { localTestWorkers } from "./local-test-workers";

const args = Bun.argv.slice(2);
const split = args.length === 0 && localTestWorkers === 2;
// Keep the integration tests in one process. Several suites use overlapping port ranges.
const groups = split ? [["./tests/"], ["--path-ignore-patterns", "tests/**"]] : [args];
const results = await Promise.all(groups.map(group => Bun.spawn(
  [process.execPath, "test", "--timeout", "30000", ...group],
  { stdin: "inherit", stdout: "inherit", stderr: "inherit" },
).exited));
process.exitCode = results.find(code => code !== 0) ?? 0;
