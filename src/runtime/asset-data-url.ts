import { encodeBase64 } from "../lib/bytes";

const mediaTypes: Readonly<Record<string, string>> = {
  png: "image/png",
  jpg: "image/jpeg",
  jpeg: "image/jpeg",
  gif: "image/gif",
  webp: "image/webp",
  svg: "image/svg+xml",
  ico: "image/x-icon",
  avif: "image/avif",
  woff: "font/woff",
  woff2: "font/woff2",
  ttf: "font/ttf",
  otf: "font/otf",
  eot: "application/vnd.ms-fontobject",
};

export function assetDataUrl(path: string, bytes: Uint8Array): string {
  const extension = path.split(".").pop()?.toLowerCase() ?? "";
  return `data:${mediaTypes[extension] ?? "application/octet-stream"};base64,${encodeBase64(bytes)}`;
}
