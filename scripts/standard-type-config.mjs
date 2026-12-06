import { readdirSync } from "node:fs";
import path from "node:path";

/** @param {string} [work] */
export function readNativeTypeConfig(ts, root, work) {
  const files = new Map();
  const system = work ? stagedTypeSystem(ts, root, work, new Map()) : ts.sys;
  const readFile = (name) => {
    const file = ts.sys.resolvePath(name);
    if (!files.has(file)) files.set(file, system.readFile(file));
    return files.get(file);
  };
  const configs = new Set();
  const host = { ...system, readFile };
  const visit = (file) => {
    if (configs.has(file)) return;
    configs.add(file);
    const { config, error } = ts.readConfigFile(file, readFile);
    if (error) return;
    const parsed = ts.parseJsonConfigFileContent(config, host, path.dirname(file), file === configFile ? { noEmit: true } : {}, file);
    for (const reference of parsed.projectReferences ?? []) visit(ts.resolveProjectReferencePath(reference));
    return parsed;
  };
  const configFile = ts.sys.resolvePath(`${root}/tsconfig.json`);
  const parsed = visit(configFile);
  return { files, parsed, system: work ? stagedTypeSystem(ts, root, work, files) : ts.sys };
}

function stagedTypeSystem(ts, root, work, configFiles) {
  const declarations = ["actions.d.ts", "functions.d.ts", "function-client.d.ts"];
  const projectPath = (file) => {
    const relative = path.relative(root, file);
    return relative === "app" || relative.startsWith(`app${path.sep}`) || declarations.includes(relative)
      ? path.join(work, relative) : file;
  };
  const readFile = (file) => {
    const absolute = ts.sys.resolvePath(file);
    if (projectPath(absolute) !== absolute) return ts.sys.readFile(projectPath(absolute));
    return configFiles.has(absolute) ? configFiles.get(absolute) : ts.sys.readFile(absolute);
  };
  const fileExists = (file) => {
    const absolute = ts.sys.resolvePath(file);
    if (projectPath(absolute) !== absolute) return ts.sys.fileExists(projectPath(absolute));
    return configFiles.has(absolute) ? configFiles.get(absolute) !== undefined : ts.sys.fileExists(absolute);
  };
  const directoryExists = (file) => ts.sys.directoryExists(projectPath(file));
  const realpath = (file) => projectPath(file) === file ? ts.sys.realpath(file) : file;
  const getEntries = (directory) => {
    const files = [];
    const directories = [];
    try {
      for (const entry of readdirSync(projectPath(directory), { withFileTypes: true })) {
        const file = path.join(directory, entry.name);
        if (directoryExists(file)) directories.push(entry.name);
        else if (fileExists(file)) files.push(entry.name);
      }
    } catch (error) {
      if (error.code !== "ENOENT" && error.code !== "ENOTDIR") throw error;
    }
    if (path.resolve(directory) === root) {
      if (!directories.includes("app") && directoryExists(path.join(root, "app"))) directories.push("app");
      for (const name of declarations) {
        if (!files.includes(name) && fileExists(path.join(root, name))) files.push(name);
      }
    }
    return { files, directories };
  };
  const readDirectory = (directory, extensions, excludes, includes, depth) => ts.matchFiles(
    directory, extensions, excludes, includes, ts.sys.useCaseSensitiveFileNames, root, depth, getEntries, realpath,
  );
  return { ...ts.sys, readFile, fileExists, directoryExists, realpath, readDirectory, getDirectories: (dir) => getEntries(dir).directories };
}

export function effectiveBundleConfig(ts, parsed, root, work) {
  const { baseUrl, paths, pathsBasePath } = parsed.options;
  const compilerOptions = Object.fromEntries(ts.serializeCompilerOptions(parsed.options));
  const base = baseUrl ?? pathsBasePath ?? root;
  const projectPath = (file) => {
    const relative = path.relative(root, file);
    return relative === "app" || relative.startsWith(`app${path.sep}`) ? path.join(work, relative) : file;
  };
  if (baseUrl || paths) compilerOptions.baseUrl = base === root ? work : projectPath(base);
  if (paths) compilerOptions.paths = Object.fromEntries(Object.entries(paths)
    .map(([alias, targets]) => [alias, targets.map(target => projectPath(path.resolve(base, target)))]));
  return JSON.stringify({ compilerOptions });
}
