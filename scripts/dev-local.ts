import { spawn, type ChildProcess } from "node:child_process";
import { mkdir } from "node:fs/promises";
import path from "node:path";
import { fileURLToPath } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const kernelPort = process.env.KONAE_KERNEL_PORT ?? "8790";
const editorPort = process.env.KONAE_EDITOR_PORT ?? "4173";
const kernelUrl = process.env.KONAE_KERNEL_URL ?? `http://127.0.0.1:${kernelPort}`;
const dataRootSetting = process.env.KONAE_DATA_DIR ?? "data/kernel-local";
const dataRoot = path.isAbsolute(dataRootSetting) ? dataRootSetting : path.resolve(root, dataRootSetting);

await mkdir(dataRoot, { recursive: true });

const children: ChildProcess[] = [];
const finishedChildren = new Set<ChildProcess>();
let stopping = false;
let resolveRun: ((code: number) => void) | undefined;
const runFinished = new Promise<number>((resolve) => { resolveRun = resolve; });

function start(command: string, args: string[], env: NodeJS.ProcessEnv) {
  const child = spawn(command, args, { cwd: root, env, stdio: "inherit" });
  children.push(child);
  child.on("error", (error) => {
    finishedChildren.add(child);
    console.error(`Could not start ${command}: ${error.message}`);
    stop(1);
  });
  child.on("exit", (code, signal) => {
    finishedChildren.add(child);
    if (stopping) return;
    const exitCode = code ?? (signal ? 1 : 0);
    if (exitCode !== 0) console.error(`${command} stopped with exit code ${exitCode}.`);
    stop(exitCode);
  });
  return child;
}

function stop(code = 0) {
  if (stopping) return;
  stopping = true;
  resolveRun?.(code);
  for (const child of children) child.kill("SIGTERM");
  const forceStop = setTimeout(() => {
    for (const child of children) child.kill("SIGKILL");
  }, 5_000);
  forceStop.unref();
}

process.on("SIGINT", () => stop(0));
process.on("SIGTERM", () => stop(0));

const kernelEnv: NodeJS.ProcessEnv = {
  ...process.env,
  KONAE_KERNEL_PORT: kernelPort,
  KONAE_EDITOR_PORT: editorPort,
  KONAE_DATA_DIR: dataRoot,
  KONAE_PUBLIC_ORIGIN: process.env.KONAE_PUBLIC_ORIGIN ?? `http://localhost:${kernelPort}`,
  KONAE_HOST_SUFFIX: process.env.KONAE_HOST_SUFFIX ?? "localhost",
  KONAE_MAIL_TRANSPORT: process.env.KONAE_MAIL_TRANSPORT ?? "development" };
delete kernelEnv.KONAE_S3_ENDPOINT;
delete kernelEnv.KONAE_S3_ACCESS_KEY;
delete kernelEnv.KONAE_S3_SECRET_KEY;
delete kernelEnv.KONAE_S3_REGION;
delete kernelEnv.KONAE_S3_BUCKET;
delete kernelEnv.KONAE_S3_PATH_STYLE;
delete kernelEnv.KONAE_COPY_S3;
delete kernelEnv.KONAE_COPY_V3_S3;
for (const name of Object.keys(kernelEnv)) {
  if (name.startsWith("KONAE_COPY_S3_")) delete kernelEnv[name];
}
const editorEnv = {
  ...process.env,
  KONAE_KERNEL_URL: kernelUrl,
  KONAE_DEV_OWNER_FILE: process.env.KONAE_DEV_AUTO_LOGIN === "0" ? undefined : path.join(dataRoot, ".env.dev-owner"),
};

console.log(`Konae editor: http://localhost:${editorPort}`);
console.log(`Konae and its Kernel: ${kernelUrl}`);
console.log(`Local app data: ${dataRoot}`);
if (editorEnv.KONAE_DEV_OWNER_FILE) console.log("The editor signs in a local development owner automatically. KONAE_DEV_AUTO_LOGIN=0 enables manual sign-in.");

start("cargo", ["run", "--manifest-path", path.join(root, "kernel-rs", "Cargo.toml"), "--bin", "konae"], kernelEnv);
start(process.execPath, ["run", "dev", "--", "--host", "127.0.0.1", "--port", editorPort, "--strictPort"], editorEnv);

const exitCode = await runFinished;
await Promise.all(children.map((child) => new Promise<void>((resolve) => {
  if (finishedChildren.has(child) || child.exitCode !== null || child.signalCode !== null) return resolve();
  child.once("exit", () => resolve());
  child.once("error", () => resolve());
})));
process.exitCode = exitCode;
