export type RoutingMode = "pages" | "spa";

export type StaticArtifact = {
  version: 1;
  entrypoint: "index.html";
  files: Record<string, string>;
  encodings?: Record<string, "base64">;
};

export const runtimeScriptAttribute: "data-konae-runtime";
export const runtimeFile: "runtime.js";
export const sourceOnlyFiles: string[];
export const routingModes: RoutingMode[];
export const routingMessage: string;
export const pathPrefixPattern: RegExp;

export function checkRouting(value: unknown): RoutingMode;
export function servedPath(source: string): string | null;
export function isDocument(html: string): boolean;
export const appEntries: string[];
export function appEntry(paths: Iterable<string>): string | null;
type CompiledEntry = { styles: string; script: string };
export function compileAppEntry(entry: string | null, bundle: (path: string) => Promise<CompiledEntry>, readStyles: () => string | Promise<string>): Promise<CompiledEntry>;
export function entryNeverRunsMessage(paths: Iterable<string>, pages: Record<string, string>, sdk?: boolean): string | null;
export function renderCapsuleDocument(input: { body: string; styles: string; script: string; runtime: string; reporter?: string; head?: string; bootstrapInHead?: boolean }): string;
export function splitFragmentHead(fragment: string): { head: string; body: string };
export function basePath(pathname: string): string;
export function runtimeLoaderScript(): string;
export function assembleStaticArtifact(input: {
  paths: string[];
  hasAsset?: (path: string) => boolean;
  read: (path: string) => Promise<string | Uint8Array>;
  compile: () => Promise<CompiledEntry>;
  bundle: (path: string) => Promise<CompiledEntry>;
  runtime: string;
  sdk?: boolean;
  head?: string;
  routing?: unknown;
  warn?: (message: string) => void;
}): Promise<StaticArtifact>;
export function stripModulePaths(code: string, held: Set<string>): string;
export function resolveReference(raw: string, from: string): string | null;
export function rewriteScriptSources(html: string, source: (raw: string) => string | undefined): string;
export function scanHtml(html: string, from: string, reference: (raw: string, from: string, kind: "asset" | "module") => void): void;
export function scanCss(css: string, from: string, reference: (raw: string, from: string, kind: "asset" | "module") => void): void;
export function isRootRelativeUrl(raw: string): boolean;
export function rootRelativeWarnings(files: Record<string, string>): { source: string; message: string }[];
