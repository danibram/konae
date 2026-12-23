import type { BuildResult, Plugin } from "esbuild-wasm";
export function nodeCompatPlugin(loadProvider?: (name: string) => Promise<string | undefined> | string | undefined): Plugin;
export function nodeCompatGlobals(): string;
export function nodeCompatBuildError(error: unknown): unknown;
export function functionBuildPlugins(actionsSource: string, onUnsupported?: (detail: { code: string; message: string }) => never): Plugin[];
export function pinnedPackageVersion(name: string, version: unknown): string;
export function bundleFunctionEntries(
  functions: Record<string, { entry: string }>,
  build: (entryPoints: { in: string; out: string }[]) => Promise<BuildResult<{ metafile: true; write: false }>>,
  invalid?: (message: string) => Error,
): Promise<Record<string, string>>;
