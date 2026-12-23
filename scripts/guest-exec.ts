import { readFile } from "node:fs/promises";
import { Writable } from "node:stream";
import { createKernel, MemoryFs, type NetBackend } from "unkernel/node";
import kernelFile from "unkernel/unkernel.wasm" with { type: "file" };

export type GuestRun = {
  distro: string;
  bun?: Uint8Array;
  inputs: Record<string, Uint8Array>;
  command: string;
  net?: NetBackend;
  signal: AbortSignal;
  capture?: string;
  maxCaptureBytes?: number;
  interactive?: boolean;
};

export const guestMemoryMiB = 1024;
export const guestPids = 128;

const setup = `
test "$(id -u)" -ne 0
mkdir -p /tmp/tools /tmp/work /tmp/home /tmp/npm-cache
if [ -f /inputs/tools.tgz ]; then tar xzf /inputs/tools.tgz -C /tmp/tools; fi
export HOME=/tmp/home PATH=/opt/konae/bin:/tmp/tools/bin:/usr/bin:/bin
export npm_config_cache=/tmp/npm-cache npm_config_audit=false npm_config_fund=false npm_config_fetch_retries=0
export npm_config_userconfig=/tmp/home/.npmrc npm_config_globalconfig=/dev/null
ln -s /tmp/tools/node_modules /tmp/node_modules
if [ -x /tmp/tools/bin/esbuild ]; then export ESBUILD_BINARY_PATH=/tmp/tools/bin/esbuild; fi
`;

export class GuestExit extends Error {
  constructor(readonly exitCode: number | null, readonly signal: number | null) {
    super(signal ? `Guest process received signal ${signal}.` : `Guest process exited with code ${exitCode}.`);
  }
}

export async function runGuest(options: GuestRun) {
  options.signal.throwIfAborted();
  const transfer = new MemoryFs();
  const bin = new MemoryFs();
  if (options.bun) bin.writeFile("/bun", options.bun, { mode: 0o555 });
  const vm = await createKernel({
    kernel: new Uint8Array(await readFile(kernelFile)),
    distro: options.distro,
    memoryMiB: guestMemoryMiB,
    log: () => {},
    net: options.net,
    mounts: {
      ...(options.bun ? { "/opt/konae/bin": { fs: bin, readOnly: true } } : {}),
      "/inputs": { fs: options.inputs, readOnly: true }, "/transfer": transfer,
    },
  });
  const stop = () => vm.stop();
  options.signal.addEventListener("abort", stop, { once: true });
  try {
    options.signal.throwIfAborted();
    const capture = options.capture ? `
test -f "$1" && test ! -L "$1"
${options.maxCaptureBytes === undefined ? "" : `test "$(stat -c %s -- "$1")" -le ${options.maxCaptureBytes}`}
cp -- "$1" /transfer/result
` : "";
    const cmd = await vm.spawn("/usr/bin/setpriv", [
      "--no-new-privs", "/usr/bin/prlimit", `--nproc=${guestPids}:${guestPids}`, "--", "/bin/sh", "-ec", setup + options.command + capture, "konae", options.capture ?? "",
    ], { pty: false });
    const input = Writable.fromWeb(cmd.stdin);
    input.on("error", () => {});
    if (options.interactive) process.stdin.pipe(input);
    else input.end();
    try {
      const copy = (dest: NodeJS.WriteStream) => new WritableStream<Uint8Array>({ write(bytes) { dest.write(bytes); } });
      const [end] = await Promise.all([
        cmd.ended, cmd.stdout.pipeTo(copy(process.stdout)), cmd.stderr.pipeTo(copy(process.stderr))]);
      if (end.type === "exit" && end.code === 0) return options.capture ? transfer.readFile("result") : undefined;
      throw new GuestExit(end.type === "exit" ? end.code : null, end.type === "signal" ? end.signal : null);
    } finally {
      process.stdin.unpipe(input);
      input.destroy();
    }
  } finally {
    options.signal.removeEventListener("abort", stop);
    vm.stop();
  }
}
