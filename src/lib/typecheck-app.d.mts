import type ts from "typescript";

export const appTypeScriptConfig: {
  compilerOptions: Record<string, string | string[] | boolean>;
  include: string[];
};

export function needsTypeCheck(paths: string[], functionEntries: string[]): boolean;

export function checkAppTypes(
  compiler: typeof ts,
  root: string,
  functionEntries: string[],
  embeddedLibraries?: Record<string, string>,
): readonly ts.Diagnostic[];
