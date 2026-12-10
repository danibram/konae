import type { BuildResult, Plugin } from "esbuild-wasm";
export function nodeCompatPlugin(loadProvider?: (name: string) => Promise<string | undefined> | string | undefined): Plugin;
export function nodeCompatGlobals(): string;
export function nodeCompatBuildError(error: unknown): unknown;
export function functionBuildPlugins(actionsSource: string): Plugin[];
export function pinnedPackageVersion(name: string, version: unknown): string;
export function bundledFunctionHasHandler(result: BuildResult<{ metafile: true }>): boolean;
