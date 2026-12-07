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
  staged?: { system?: ts.System; parsed?: ts.ParsedCommandLine; configPath?: string },
): readonly ts.Diagnostic[];

export function formatAppTypeDiagnostics(compiler: typeof ts, root: string, diagnostics: readonly ts.Diagnostic[]): string;
