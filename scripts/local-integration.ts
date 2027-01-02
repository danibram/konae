import { beforeAll } from "bun:test";
import path from "node:path";
import { buildKernel, kernelBinary } from "../tests/kernel-harness";

export function useLocalKernel(override = process.env.KONAE_KERNEL_BIN) {
  if (override) return path.resolve(override);
  beforeAll(buildKernel, 180_000);
  return path.join(path.dirname(kernelBinary), "kernel");
}
