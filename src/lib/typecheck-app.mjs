export const appTypeScriptConfig = {
  compilerOptions: {
    target: "ES2022",
    lib: ["ES2022", "DOM", "DOM.Iterable"],
    module: "ESNext",
    moduleResolution: "Bundler",
    jsx: "react-jsx",
    allowImportingTsExtensions: true,
    resolveJsonModule: true,
    isolatedModules: true,
    skipLibCheck: true,
    noEmit: true,
  },
  include: ["app/src", "app/functions", "actions.d.ts", "functions.d.ts", "function-client.d.ts"],
};

const implementationFile = (file) => /\.(?:ts|tsx|mts|cts)$/.test(file) && !/\.d\.[mc]?ts$/.test(file);

export function needsTypeCheck(paths, functionEntries) {
  return functionEntries.some(implementationFile)
    || paths.some((file) => (file.startsWith("src/") || file.startsWith("functions/")) && implementationFile(file));
}

export function checkAppTypes(ts, root, functionEntries, embeddedLibraries) {
  const configPath = ts.sys.resolvePath(`${root}/tsconfig.json`);
  const hasConfig = ts.sys.fileExists(configPath);
  const config = hasConfig ? ts.readConfigFile(configPath, ts.sys.readFile) : { config: appTypeScriptConfig };
  if (config.error) return [config.error];

  const parsed = ts.parseJsonConfigFileContent(config.config, ts.sys, root, { noEmit: true }, hasConfig ? configPath : undefined);
  const entries = functionEntries.filter(implementationFile).map((file) => ts.sys.resolvePath(`${root}/app/${file}`));
  const declarations = ["actions.d.ts", "functions.d.ts", "function-client.d.ts"]
    .map((file) => ts.sys.resolvePath(`${root}/${file}`))
    .filter((file) => ts.sys.fileExists(file));
  const rootNames = [...new Set([...parsed.fileNames, ...entries, ...declarations])];
  const errors = entries.length ? parsed.errors.filter((error) => error.code !== 18003) : parsed.errors;
  const host = ts.createCompilerHost(parsed.options);

  if (embeddedLibraries) {
    const libPath = ts.sys.resolvePath(ts.getDefaultLibFilePath(parsed.options)).replaceAll("\\", "/");
    const libDirectory = libPath.slice(0, libPath.lastIndexOf("/") + 1);
    const embeddedLibrary = (fileName) => {
      const normalized = ts.sys.resolvePath(fileName).replaceAll("\\", "/");
      return normalized.startsWith(libDirectory) ? embeddedLibraries[normalized.slice(libDirectory.length)] : undefined;
    };
    const fileExists = host.fileExists.bind(host);
    const readFile = host.readFile.bind(host);
    const getSourceFile = host.getSourceFile.bind(host);
    host.fileExists = (fileName) => embeddedLibrary(fileName) !== undefined || fileExists(fileName);
    host.readFile = (fileName) => embeddedLibrary(fileName) ?? readFile(fileName);
    host.getSourceFile = (fileName, languageVersion, onError, shouldCreateNewSourceFile) => {
      const library = embeddedLibrary(fileName);
      return library === undefined
        ? getSourceFile(fileName, languageVersion, onError, shouldCreateNewSourceFile)
        : ts.createSourceFile(fileName, library, languageVersion);
    };
  }

  const program = ts.createProgram({ rootNames, options: parsed.options, projectReferences: parsed.projectReferences, host });
  return [...errors, ...ts.getPreEmitDiagnostics(program)];
}
