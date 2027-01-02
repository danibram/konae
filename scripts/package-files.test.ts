import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { mkdtemp, readFile, readdir, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import path from "node:path";
import { createTar } from "../src/lib/tar";
import { McpClient } from "../src/mcp/client";
import { downloadToFile, writeTarFile } from "./package-files";

test("a failed download leaves room for a retry and preserves an existing file", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "konae-download-"));
  const file = path.join(root, "database.sqlite");
  const bytes = Buffer.from("database snapshot");
  const transfer = {
    transferId: "database", size: bytes.length, chunkBytes: 4,
    sha256: createHash("sha256").update(bytes).digest("hex"),
  };
  const cancellations: string[] = [];
  class DownloadClient extends McpClient {
    override async call<T>(name: string, args: { offset: number }) {
      expect(name).toBe("transfer_read");
      const { offset } = args;
      const data = bytes.subarray(offset, offset + transfer.chunkBytes);
      return { data: data.toString("base64"), offset, nextOffset: offset + data.length } as T;
    }
    override async cancel(id: string) { cancellations.push(id); }
  }
  const client = new DownloadClient();
  try {
    await expect(downloadToFile(client, { ...transfer, sha256: "0".repeat(64) }, file)).rejects.toThrow("checksum mismatch");
    expect(await readdir(root)).toEqual([]);
    await downloadToFile(client, { ...transfer, transferId: "retry" }, file);
    await expect(downloadToFile(client, { ...transfer, transferId: "collision" }, file)).rejects.toThrow("EEXIST");
    expect(await readFile(file)).toEqual(bytes);
    expect(cancellations).toEqual(["database", "retry", "collision"]);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});

test("a tar retry writes every block after a short source file", async () => {
  const root = await mkdtemp(path.join(tmpdir(), "konae-tar-"));
  const file = path.join(root, "image.blob");
  const archive = path.join(root, "files.tar");
  const bytes = Buffer.alloc(1024 * 1024 + 1, 0xab);
  bytes[bytes.length - 1] = 0xff;
  const entry = { path: "image.blob", file, size: bytes.length };
  try {
    await writeFile(file, bytes.subarray(0, -1));
    await expect(writeTarFile(archive, [entry])).rejects.toThrow("shorter than its manifest size");
    await writeFile(file, bytes);
    await writeTarFile(archive, [entry]);
    const expected = createTar([{ path: entry.path, contents: bytes, mode: 0o600 }]);
    expect((await readFile(archive)).equals(expected)).toBe(true);
  } finally {
    await rm(root, { recursive: true, force: true });
  }
});
