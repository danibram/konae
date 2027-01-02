import { availableParallelism, totalmem } from "node:os";

export const localTestWorkers = availableParallelism() >= 4 && totalmem() >= 8 * 1024 ** 3 ? 2 : 1;
