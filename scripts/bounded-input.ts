import { concatenateBytes } from "../src/lib/bytes";

export function decodeChunks(chunks: Uint8Array[], length: number) {
  return new TextDecoder("utf-8", { fatal: true }).decode(concatenateBytes(chunks, length));
}

export async function readBoundedText(stream: ReadableStream<Uint8Array> | null, maxBytes: number, label: string) {
  if (!stream) return "";
  const reader = stream.getReader();
  const chunks: Uint8Array[] = [];
  let length = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) return decodeChunks(chunks, length);
    length += value.byteLength;
    if (length > maxBytes) {
      await reader.cancel();
      throw Error(`${label} exceeds ${maxBytes} bytes.`);
    }
    chunks.push(value);
  }
}
