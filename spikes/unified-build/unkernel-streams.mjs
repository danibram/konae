import assert from "node:assert/strict";
import { readFile } from "node:fs/promises";
import path from "node:path";
import { pathToFileURL } from "node:url";

const [sdkEntry, distro] = process.argv.slice(2);
if (!sdkEntry || !distro) throw Error("Pass the installed unkernel/dist/node.mjs and a matching Debian .erofs image.");
const sdk = pathToFileURL(path.resolve(sdkEntry));
const { version } = JSON.parse(await readFile(new URL("../package.json", sdk), "utf8"));
const { createKernel } = await import(sdk.href);
const vm = await createKernel({ distro: path.resolve(distro), memoryMiB: 384, log: () => {} });
const deadline = setTimeout(() => {
  vm.stop();
  console.error("The guest did not finish the pipe test in 30 seconds.");
  process.exit(2);
}, 30_000);

try {
  const cmd = await vm.spawn("sh", ["-c", "echo out-ready; echo err-ready >&2; read reply; echo received-$reply; exit 7"], { pty: false });
  const output = { stdout: "", stderr: "" };
  const ready = Promise.withResolvers();
  function sink(channel) {
    return new WritableStream({
      write(bytes) {
        output[channel] += Buffer.from(bytes).toString("ascii");
        if (output.stdout.includes("out-ready\n") && output.stderr.includes("err-ready\n")) ready.resolve();
      },
    });
  }
  const drained = Promise.all([cmd.stdout.pipeTo(sink("stdout")), cmd.stderr.pipeTo(sink("stderr"))]);
  await ready.promise;
  const writer = cmd.stdin.getWriter();
  await writer.write(Buffer.from("ok\n"));
  await writer.close();
  const [exit] = await Promise.all([cmd.ended, drained]);
  assert.deepEqual(exit, { type: "exit", code: 7 });
  assert.deepEqual(output, { stdout: "out-ready\nreceived-ok\n", stderr: "err-ready\n" });

  const sleeper = await vm.spawn("sleep", ["20"], { pty: false });
  const drain = stream => stream.pipeTo(new WritableStream());
  sleeper.kill("TERM");
  const [cancelled] = await Promise.all([sleeper.ended, drain(sleeper.stdout), drain(sleeper.stderr)]);
  assert.equal(cancelled.type, "signal");
  assert.equal(cancelled.signal, 15);
  console.log(JSON.stringify({ sdk: version, host: process.version, output, exit, cancelled }, null, 2));
} finally {
  clearTimeout(deadline);
  vm.stop();
}
