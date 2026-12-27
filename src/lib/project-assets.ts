export type Asset = { path: string; size: number; sha256: string };

export function checkAssetSize(files: number, bytes: number) {
  if (files > 50_000 || bytes > 256 * 1024 * 1024) throw Error("assets/ exceeds 256 MiB or 50000 files.");
}

export async function encodeAssetBundle(
  files: readonly Asset[],
  read: (file: Asset) => Uint8Array | Promise<Uint8Array>,
  published: Record<string, string> = {},
) {
  let total = 0;
  let changed = 0;
  const index = files.map(file => {
    total += file.size;
    if (published[file.path] === file.sha256) return { ...file, reuse: true };
    changed += file.size;
    return file;
  });
  checkAssetSize(index.length, total);
  const header = new TextEncoder().encode(JSON.stringify(index) + "\n");
  if (header.length > 24 * 1024 * 1024) throw Error("The assets index exceeds 24 MiB.");
  const bundle = new Uint8Array(header.length + changed);
  bundle.set(header);
  let offset = header.length;
  for (const file of index) {
    if ("reuse" in file) continue;
    const bytes = await read(file);
    if (bytes.length !== file.size) throw Error(`assets/${file.path} changed while reading it.`);
    bundle.set(bytes, offset);
    offset += bytes.length;
  }
  return bundle;
}
