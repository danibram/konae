import { createHash } from "node:crypto";
import { mkdir, open, rm, writeFile } from "node:fs/promises";
import path from "node:path";
import type { FolderEntry } from "../src/lib/app-folder";
import { blockLimit, decodeBase64, McpError, type McpClient, type Transfer } from "../src/mcp/client";
import { normalizeArchivePath, tarHeader, tarPadding, type TarEntry } from "../src/lib/tar";

export async function downloadToFile(client: McpClient, transfer: Transfer, file: string) {
  if (!Number.isSafeInteger(transfer.size) || transfer.size < 0) throw new McpError("Invalid MCP download size.");
  const block = blockLimit(transfer);
  const hash = createHash("sha256");
  const output = await open(file, "wx", 0o600);
  try {
    let offset = 0;
    while (offset < transfer.size) {
      const read = await client.call<{ data: string; offset: number; nextOffset: number }>("transfer_read", { transferId: transfer.transferId, offset });
      const data = decodeBase64(read.data);
      if (read.offset !== offset || !data.length || data.length > block || read.nextOffset !== offset + data.length || read.nextOffset > transfer.size) {
        throw new McpError("Invalid MCP download block.");
      }
      await output.write(data, 0, data.length, offset);
      hash.update(data);
      offset = read.nextOffset;
    }
    await output.sync();
    if (hash.digest("hex") !== transfer.sha256) throw new McpError("MCP download checksum mismatch.");
  } finally {
    await output.close();
    await client.cancel(transfer.transferId).catch(() => {});
  }
}

const fileBlockBytes = 1024 * 1024;

async function readFileChunks(
  file: string,
  size: number,
  block: Uint8Array | number,
  consume: (bytes: Uint8Array, offset: number) => void | Promise<void>,
  shortMessage?: string,
) {
  const input = await open(file, "r");
  try {
    const buffer = typeof block === "number" ? new Uint8Array(block) : block;
    let offset = 0;
    while (offset < size) {
      const { bytesRead } = await input.read(buffer, 0, Math.min(buffer.length, size - offset), offset);
      if (bytesRead === 0) {
        if (shortMessage) throw new Error(shortMessage);
        break;
      }
      await consume(buffer.subarray(0, bytesRead), offset);
      offset += bytesRead;
    }
    return offset;
  } finally {
    await input.close();
  }
}

export async function checksumFile(file: string) {
  const hash = createHash("sha256");
  const size = await readFileChunks(file, Infinity, fileBlockBytes, (bytes) => { hash.update(bytes); });
  return { size, sha256: hash.digest("hex") };
}

export async function uploadFromFile(client: McpClient, file: string, sized: { size: number; sha256: string }, args: { projectId: string; component: string }, begun?: (transfer: Transfer) => void): Promise<Transfer> {
  const transfer = await client.call<Transfer>("transfer_begin", { size: sized.size, sha256: sized.sha256, ...args });
  begun?.(transfer);
  try {
    if (!Number.isSafeInteger(transfer.chunkBytes) || transfer.chunkBytes <= 0) throw new McpError("transfer_begin answered no valid chunkBytes.");
    await readFileChunks(file, sized.size, transfer.chunkBytes, async (bytes, offset) => {
      await client.call("transfer_write", { transferId: transfer.transferId, offset, data: Buffer.from(bytes).toString("base64") });
    }, `${file} is shorter than ${sized.size} bytes.`);
    await client.call("transfer_complete", { transferId: transfer.transferId });
    return transfer;
  } catch (error) {
    await client.cancel(transfer.transferId).catch(() => {});
    throw error;
  }
}

export type FileTarEntry = { path: string; file: string; size: number; mode?: number };

export async function writeTarFile(output: string, entries: readonly (TarEntry | FileTarEntry)[]) {
  const target = await open(output, "wx", 0o600);
  const buffer = new Uint8Array(fileBlockBytes);
  try {
    for (const entry of entries) {
      const path = normalizeArchivePath(entry.path);
      if ("file" in entry) {
        await target.write(tarHeader(path, entry.size, entry.mode ?? 0o600));
        await readFileChunks(entry.file, entry.size, buffer, async (bytes) => { await target.write(bytes); },
          `${entry.file} is shorter than its manifest size.`);
        await target.write(new Uint8Array(tarPadding(entry.size)));
      } else {
        const contents = typeof entry.contents === "string" ? new TextEncoder().encode(entry.contents) : entry.contents;
        await target.write(tarHeader(path, contents.length, entry.mode ?? 0o644));
        await target.write(contents);
        await target.write(new Uint8Array(tarPadding(contents.length)));
      }
    }
    await target.write(new Uint8Array(1024));
    await target.sync();
  } catch (error) {
    await target.close();
    await rm(output, { force: true });
    throw error;
  }
  await target.close();
}

export async function writeFolderEntries(directory: string, entries: Iterable<FolderEntry>, label = "folder") {
  const root = path.resolve(directory);
  for (const entry of entries) {
    const target = path.resolve(root, entry.path);
    if (!target.startsWith(root + path.sep)) throw Error(`Invalid ${label} path ${entry.path}.`);
    await mkdir(path.dirname(target), { recursive: true });
    await writeFile(target, entry.contents);
  }
}
