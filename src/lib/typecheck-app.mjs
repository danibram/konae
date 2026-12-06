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

export function formatAppTypeDiagnostics(ts, root, diagnostics) {
  return ts.formatDiagnostics(diagnostics, {
    getCurrentDirectory: () => root,
    getCanonicalFileName: (file) => file,
    getNewLine: () => ts.sys.newLine,
  });
}

/** @param {{ system?: import("typescript").System, parsed?: import("typescript").ParsedCommandLine, configPath?: string }} [staged] */
export function checkAppTypes(ts, root, functionEntries, embeddedLibraries, staged) {
  const system = staged?.system ?? ts.sys;
  const configPath = ts.sys.resolvePath(staged?.configPath ?? `${root}/tsconfig.json`);
  const entries = functionEntries.filter(implementationFile).map((file) => ts.sys.resolvePath(`${root}/app/${file}`));
  const declarations = ["actions.d.ts", "functions.d.ts", "function-client.d.ts"]
    .map((file) => ts.sys.resolvePath(`${root}/${file}`))
    .filter((file) => system.fileExists(file));

  if (staged?.configPath) {
    const projects = new Map();
    const visited = new Set();
    const configErrors = [];
    const readProject = (file) => {
      if (visited.has(file)) return;
      visited.add(file);
      const { parsed, error } = readTypeConfig(ts, system, file, true, {});
      if (error) configErrors.push(error);
      for (const reference of parsed?.projectReferences ?? []) readProject(ts.resolveProjectReferencePath(reference));
      if (parsed) projects.set(file, parsed);
    };
    readProject(configPath);
    if (configErrors.length) return configErrors;
    const selected = new Set([...projects.values()].flatMap(parsed => parsed.fileNames));
    const outputs = { files: new Map(), directories: new Set() };
    for (const [file, parsed] of projects) {
      const extraEntries = file === configPath ? entries.filter(entry => !selected.has(entry)) : [];
      const emitDeclarations = file !== configPath && parsed.options.composite && !parsed.options.noEmit;
      if (!extraEntries.length && !parsed.options.checkJs && !parsed.fileNames.length) {
        const diagnostics = parsed.errors.filter(error => error.code !== 18003);
        if (diagnostics.length) return diagnostics;
        continue;
      }
      const diagnostics = checkProgram(ts, root, parsed, extraEntries, declarations, embeddedLibraries, staged.system, { outputs, emitDeclarations });
      if (diagnostics.length) return diagnostics;
    }
    return [];
  }

  const { parsed, error } = staged?.parsed ? { parsed: staged.parsed } : readTypeConfig(ts, system, configPath, system.fileExists(configPath));
  if (error) return [error];
  return checkProgram(ts, root, parsed, entries, declarations, embeddedLibraries, staged?.system);
}

function readTypeConfig(ts, system, configPath, hasConfig, options = { noEmit: true }) {
  const config = hasConfig ? ts.readConfigFile(configPath, system.readFile) : { config: appTypeScriptConfig };
  if (config.error) return { error: config.error };
  const configDirectory = configPath.slice(0, configPath.lastIndexOf("/"));
  const parsed = ts.parseJsonConfigFileContent(config.config, system, configDirectory, options, hasConfig ? configPath : undefined);
  return { parsed };
}

function checkProgram(ts, root, parsed, entries, declarations, embeddedLibraries, system, project) {
  const rootNames = [...new Set([...parsed.fileNames, ...entries, ...declarations])];
  const errors = entries.length ? parsed.errors.filter((error) => error.code !== 18003) : parsed.errors;
  const options = project?.emitDeclarations
    ? { ...parsed.options, noEmit: false, emitDeclarationOnly: true }
    : { ...parsed.options, noEmit: true };
  const host = ts.createCompilerHost(options);
  if (system) {
    for (const method of ["readFile", "fileExists", "directoryExists", "realpath", "readDirectory", "getDirectories"]) host[method] = system[method];
    host.getCurrentDirectory = () => root;
  }

  if (embeddedLibraries || project?.outputs.files.size) {
    const normalizedPath = (fileName) => ts.sys.resolvePath(fileName).replaceAll("\\", "/");
    const libPath = embeddedLibraries ? normalizedPath(ts.getDefaultLibFilePath(options)) : "";
    const libDirectory = libPath.slice(0, libPath.lastIndexOf("/") + 1);
    const inMemorySource = (fileName) => {
      const normalized = normalizedPath(fileName);
      return project?.outputs.files.get(normalized) ??
        (embeddedLibraries && normalized.startsWith(libDirectory) ? embeddedLibraries[normalized.slice(libDirectory.length)] : undefined);
    };
    const fileExists = host.fileExists.bind(host);
    const directoryExists = host.directoryExists.bind(host);
    const readFile = host.readFile.bind(host);
    const getSourceFile = host.getSourceFile.bind(host);
    host.fileExists = (fileName) => inMemorySource(fileName) !== undefined || fileExists(fileName);
    host.directoryExists = (directory) => project?.outputs.directories.has(normalizedPath(directory)) || directoryExists(directory);
    host.readFile = (fileName) => inMemorySource(fileName) ?? readFile(fileName);
    host.getSourceFile = (fileName, languageVersion, onError, shouldCreateNewSourceFile) => {
      const contents = inMemorySource(fileName);
      return contents === undefined
        ? getSourceFile(fileName, languageVersion, onError, shouldCreateNewSourceFile)
        : ts.createSourceFile(fileName, contents, languageVersion);
    };
  }

  const program = ts.createProgram({ rootNames, options, projectReferences: parsed.projectReferences, host });
  if (project && !project.emitDeclarations && !options.checkJs && !rootNames.some(implementationFile)) {
    const app = ts.sys.resolvePath(`${root}/app`) + "/";
    const hasImportedTypes = program.getSourceFiles().some(file =>
      file.fileName.startsWith(app) && implementationFile(file.fileName) && !program.isSourceFileFromExternalLibrary(file));
    if (!hasImportedTypes) return errors;
  }
  const diagnostics = [...errors, ...ts.getPreEmitDiagnostics(program)];
  if (diagnostics.length || !project?.emitDeclarations) return diagnostics;
  const { files, directories } = project.outputs;
  const emitted = program.emit(undefined, (fileName, contents) => {
    if (!/\.d\.[mc]?ts$/.test(fileName)) return;
    const file = ts.sys.resolvePath(fileName).replaceAll("\\", "/");
    files.set(file, contents);
    let directory = file.slice(0, file.lastIndexOf("/"));
    while (directory && !directories.has(directory)) {
      directories.add(directory);
      directory = directory.slice(0, Math.max(0, directory.lastIndexOf("/")));
    }
  }, undefined, true);
  return emitted.diagnostics;
}
