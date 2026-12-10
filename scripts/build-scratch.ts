import { rm } from "node:fs/promises";

export async function withScratchDirectory<T>(create: Promise<string>, run: (directory: string) => Promise<T>): Promise<T> {
  const directory = await create;
  try {
    return await run(directory);
  } finally {
    await rm(directory, { recursive: true, force: true });
  }
}
