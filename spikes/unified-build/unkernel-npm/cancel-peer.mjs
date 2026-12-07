import assert from "node:assert/strict";
import { fork } from "node:child_process";
import { once } from "node:events";
import { mkdtemp, mkdir, readFile, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import { setTimeout as delay } from "node:timers/promises";

const [sdk, distro, id, work] = process.argv.slice(2);
if (!distro) throw Error("Pass unkernel/dist/node.mjs and Debian .erofs");
if (id) {
  const { createKernel, nodeFs } = await import(pathToFileURL(path.resolve(sdk)));
  const vm = await createKernel({ distro, memoryMiB: 384, mounts: { "/job": nodeFs(work) } });
  try {
    const resume = once(process, "message");
    const cmd = await vm.spawn("sh", ["-ec", `
      sh -c 'while true; do echo "$1" >>/job/ticks; sleep 0.1; done' sh "$1" &
      child=$!
      while ! test -s /job/ticks; do sleep 0.1; done
      echo ready
      read answer
      kill "$child"
      wait "$child" || true
      echo "$answer" >/job/done
    `, "sh", id], { pty: false });
    let text = "";
    const drains = Promise.all([cmd.stdout.pipeTo(new WritableStream({ write(bytes) {
      text += Buffer.from(bytes).toString();
      if (text === "ready\n") process.send("ready");
    } })), cmd.stderr.pipeTo(new WritableStream())]);
    await resume;
    const input = cmd.stdin.getWriter();
    await input.write(Buffer.from(id + "\n"));
    await input.close();
    const [exit] = await Promise.all([cmd.ended, drains]);
    assert.deepEqual(exit, { type: "exit", code: 0 });
  } finally { vm.stop(); process.disconnect(); }
} else {
  const root = await mkdtemp(path.join(tmpdir(), "konae-peer-"));
  const workers = [];
  const timeout = setTimeout(() => workers.forEach(child => child.kill("SIGKILL")), 45_000);
  try {
    const jobs = await Promise.all(["a", "b"].map(async name => {
      const dir = path.join(root, name);
      await mkdir(dir);
      const child = fork(fileURLToPath(import.meta.url), [sdk, distro, name, dir], { stdio: ["ignore", "ignore", "inherit", "ipc"] });
      workers.push(child);
      const exit = once(child, "exit");
      await Promise.race([once(child, "message"), exit.then(() => { throw Error("Job exited before ready"); })]);
      return { child, dir, exit };
    }));
    const [a, b] = jobs;
    a.child.kill("SIGKILL");
    assert.deepEqual(await a.exit, [null, "SIGKILL"]);
    const ticks = job => readFile(path.join(job.dir, "ticks"), "utf8");
    const stopped = await ticks(a);
    const before = await ticks(b);
    await delay(500);
    assert.equal(await ticks(a), stopped);
    assert.ok((await ticks(b)).length > before.length);
    assert.match(stopped, /^(a\n)+$/);
    assert.match(await ticks(b), /^(b\n)+$/);
    b.child.send("finish");
    assert.deepEqual(await b.exit, [0, null]);
    assert.equal(await readFile(path.join(b.dir, "done"), "utf8"), "b\n");
    await assert.rejects(readFile(path.join(a.dir, "done")), { code: "ENOENT" });
    console.log(JSON.stringify({ cancelled: "SIGKILL", observationMs: 500, cancelledWritesStopped: true, peerExit: 0, peerReadback: "b" }));
  } finally {
    clearTimeout(timeout);
    workers.forEach(child => { if (child.exitCode === null && !child.signalCode) child.kill("SIGKILL"); });
    await rm(root, { recursive: true, force: true });
  }
}
