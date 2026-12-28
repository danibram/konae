import { decodeBase64, encodeBase64 } from "./bytes";
import type { MiniAppProject, ProjectFile } from "./types";

export type SourceFiles = Pick<MiniAppProject, "files" | "encodings">;

export const SOURCES_FOLDER = "app";

const utf8 = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true });

export function utf8Text(bytes: Uint8Array): string | null {
  try { return utf8.decode(bytes); } catch { return null; }
}

export function sourceFilesFrom(entries: Iterable<readonly [ProjectFile, Uint8Array]>, declared?: SourceFiles["encodings"]): SourceFiles {
  if (declared !== undefined && (!declared || typeof declared !== "object" || Array.isArray(declared)
    || Object.values(declared).some(encoding => encoding !== "base64"))) {
    throw new Error('konae.json sourceEncodings must map app file paths to "base64".');
  }
  const files: Record<ProjectFile, string> = Object.create(null);
  const encodings: Record<ProjectFile, "base64"> = Object.create(null);
  for (const [path, bytes] of entries) {
    const text = declared?.[path] === "base64" ? null : utf8Text(bytes);
    if (text === null) { files[path] = encodeBase64(bytes); encodings[path] = "base64"; } else files[path] = text;
  }
  return Object.keys(encodings).length ? { files, encodings } : { files };
}

export function changedSourcePaths(base: SourceFiles, next: SourceFiles, priorityPaths: readonly ProjectFile[] = []) {
  const paths = new Set([...priorityPaths, ...Object.keys(base.files), ...Object.keys(next.files)]);
  return [...paths].filter(path => {
    if (!Object.hasOwn(base.files, path)) return Object.hasOwn(next.files, path);
    return !Object.hasOwn(next.files, path) || base.files[path] !== next.files[path] || isEncoded(base, path) !== isEncoded(next, path);
  });
}

export function isEncoded(source: SourceFiles, path: ProjectFile): boolean {
  return source.encodings?.[path] === "base64" && Object.hasOwn(source.files, path);
}

export function sourceBytes(source: SourceFiles, path: ProjectFile): Uint8Array {
  const contents = source.files[path] ?? "";
  return isEncoded(source, path) ? decodeBase64(contents) : new TextEncoder().encode(contents);
}

export function sourceContents(source: SourceFiles, path: ProjectFile, decode = decodeBase64): string | Uint8Array {
  return isEncoded(source, path) ? decode(source.files[path]!) : source.files[path]!;
}

export function folderFileEntries(source: SourceFiles, folder = SOURCES_FOLDER, decode = decodeBase64) {
  return Object.keys(source.files).map(file => ({ path: `${folder}/${file}`, contents: sourceContents(source, file, decode) }));
}

export function textFiles(source: SourceFiles): Record<ProjectFile, string> {
  if (!source.encodings) return source.files;
  return Object.fromEntries(Object.entries(source.files).filter(([path]) => !isEncoded(source, path)));
}

export function keptEncodings(
  encodings: SourceFiles["encodings"],
  files: Record<ProjectFile, string>,
  { rename = (path: ProjectFile) => path, replaced = [] }: { rename?: (path: ProjectFile) => ProjectFile; replaced?: readonly ProjectFile[] } = {},
): SourceFiles["encodings"] {
  if (!encodings) return undefined;
  const kept = Object.fromEntries(Object.keys(encodings).map(rename).filter((path) => Object.hasOwn(files, path) && !replaced.includes(path)).map((path) => [path, "base64" as const]));
  return Object.keys(kept).length ? kept : undefined;
}
