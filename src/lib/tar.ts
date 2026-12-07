export type TarEntry = {
  path: string;
  contents: string | Uint8Array;
  mode?: number;
};

const blockSize = 512;
const regularFile = 0x30;
const paxHeader = 0x78;
const encoder = new TextEncoder();

export function createTar(entries: readonly TarEntry[]): Uint8Array {
  const chunks: Uint8Array[] = [];
  for (const entry of entries) {
    const path = normalizeArchivePath(entry.path);
    const contents = typeof entry.contents === "string" ? encoder.encode(entry.contents) : entry.contents;
    const header = tarHeader(path, contents.length, entry.mode ?? 0o644);
    chunks.push(header, contents, new Uint8Array(tarPadding(contents.length)));
  }
  chunks.push(new Uint8Array(blockSize * 2));
  return concatenate(chunks);
}

export function normalizeArchivePath(value: string): string {
  const path = value.replaceAll("\\", "/");
  const parts = path.split("/");
  if (!path || /[\0-\x1f]/.test(path) || path.startsWith("/") || /^[A-Za-z]:/.test(path) || parts.some((part) => !part || part === "." || part === "..")) {
    throw new Error(`Invalid archive path: ${value}`);
  }
  return path;
}

export function tarHeader(path: string, size: number, mode: number): Uint8Array {
  const split = splitUstarPath(path);
  if (split) return header(split, size, mode);
  const field = ` path=${path}\n`;
  const bytes = encoder.encode(field).length;
  let length = bytes + 1;
  while (length !== bytes + String(length).length) length = bytes + String(length).length;
  const record = encoder.encode(String(length) + field);
  return concatenate([
    header({ name: "PaxHeaders/path" }, record.length, 0o644, paxHeader),
    record,
    new Uint8Array(tarPadding(record.length)),
    header({ name: "PaxFile" }, size, mode),
  ]);
}

function header(split: { name: string; prefix?: string }, size: number, mode: number, type = regularFile): Uint8Array {
  const header = new Uint8Array(blockSize);
  writeString(header, 0, 100, split.name);
  writeOctal(header, 100, 8, mode);
  writeOctal(header, 108, 8, 0);
  writeOctal(header, 116, 8, 0);
  writeOctal(header, 124, 12, size);
  writeOctal(header, 136, 12, 0);
  header.fill(32, 148, 156);
  header[156] = type;
  writeString(header, 257, 6, "ustar\0");
  writeString(header, 263, 2, "00");
  if (split.prefix) writeString(header, 345, 155, split.prefix);
  const checksum = header.reduce((sum, byte) => sum + byte, 0);
  writeOctal(header, 148, 8, checksum);
  return header;
}

function splitUstarPath(path: string): { name: string; prefix?: string } | undefined {
  if (encoder.encode(path).length <= 100) return { name: path };
  const segments = path.split("/");
  for (let index = segments.length - 1; index > 0; index -= 1) {
    const name = segments.slice(index).join("/");
    const prefix = segments.slice(0, index).join("/");
    if (encoder.encode(name).length <= 100 && encoder.encode(prefix).length <= 155) return { name, prefix };
  }
}

function writeString(target: Uint8Array, offset: number, width: number, value: string) {
  const encoded = encoder.encode(value);
  if (encoded.length > width) throw new Error("Tar field is too long.");
  target.set(encoded, offset);
}

function writeOctal(target: Uint8Array, offset: number, width: number, value: number) {
  const digits = Math.trunc(value).toString(8).padStart(width - 1, "0");
  if (digits.length >= width) throw new Error("Tar numeric field is too large.");
  writeString(target, offset, width, `${digits}\0`);
}

export function tarPadding(size: number) {
  return (blockSize - (size % blockSize)) % blockSize;
}

function concatenate(chunks: readonly Uint8Array[]): Uint8Array {
  const result = new Uint8Array(chunks.reduce((total, chunk) => total + chunk.length, 0));
  let offset = 0;
  for (const chunk of chunks) {
    result.set(chunk, offset);
    offset += chunk.length;
  }
  return result;
}

export function readTar(archive: Uint8Array): { path: string; contents: Uint8Array }[] {
  const decoder = new TextDecoder();
  const field = (block: Uint8Array, offset: number, width: number) => decoder.decode(block.subarray(offset, offset + width)).replace(/\0.*$/s, "");
  const entries: { path: string; contents: Uint8Array }[] = [];
  let offset = 0;
  let extendedPath: string | undefined;
  while (offset + blockSize <= archive.length) {
    const header = archive.subarray(offset, offset + blockSize);
    if (header.every((byte) => byte === 0)) break;
    const name = field(header, 0, 100);
    const prefix = field(header, 345, 155);
    const sizeField = field(header, 124, 12).trim();
    const size = /^[0-7]*$/.test(sizeField) ? Number.parseInt(sizeField || "0", 8) : NaN;
    const start = offset + blockSize;
    if (!Number.isSafeInteger(size) || start + size > archive.length) throw new Error("The archive is cut short.");
    if (header[156] === paxHeader) {
      extendedPath = paxPath(archive.subarray(start, start + size), decoder);
    } else {
      if (header[156] === regularFile || header[156] === 0) {
        entries.push({ path: normalizeArchivePath(extendedPath ?? (prefix ? `${prefix}/${name}` : name)), contents: archive.slice(start, start + size) });
      }
      extendedPath = undefined;
    }
    offset = start + size + tarPadding(size);
  }
  return entries;
}

function paxPath(records: Uint8Array, decoder: TextDecoder) {
  let path: string | undefined;
  let offset = 0;
  while (offset < records.length) {
    const space = records.indexOf(32, offset);
    const count = space < 0 ? "" : decoder.decode(records.subarray(offset, space));
    const end = offset + Number(count);
    if (!/^[1-9][0-9]*$/.test(count) || !Number.isSafeInteger(end) || end <= space + 1
      || end > records.length || records[end - 1] !== 10) {
      throw new Error("Invalid PAX archive entry.");
    }
    const value = decoder.decode(records.subarray(space + 1, end - 1));
    if (value.startsWith("path=")) path = normalizeArchivePath(value.slice(5));
    offset = end;
  }
  return path;
}
