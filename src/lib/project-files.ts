import { isRelativePath } from "./relative-path";
import { keptEncodings } from "./source-files";
import { checkSources } from "./source-rules";
export type ProjectTree = {
  files: Record<string, string>;
  directories: string[];
  encodings?: Record<string, "base64">;
};

export const protectedProjectPaths: ReadonlySet<string> = new Set(["index.html", "styles.css", "app.js"]);
const reservedProjectPaths = new Set(["index.html", "styles.css", "app.js", "schema.sql", "actions.json", "schema-transforms.json"]);
const optionalProtectedFiles = new Set(["schema-transforms.json"]);

export function foldPath(path: string): string {
  return path.normalize("NFC").toLowerCase();
}

export function reservedPathConflict(path: string): string | null {
  const folded = foldPath(path);
  for (const reserved of reservedProjectPaths) {
    if (folded === reserved || folded.startsWith(`${reserved}/`)) return reserved;
  }
  return null;
}

export function existingFile(files: Record<string, string>, path: string): string | null {
  const folded = foldPath(path);
  for (const name of Object.keys(files)) {
    if (typeof files[name] === "string" && foldPath(name) === folded) return name;
  }
  return null;
}

export function existingDirectory(directories: Iterable<string>, path: string): string | null {
  const folded = foldPath(path);
  for (const name of directories) {
    if (foldPath(name) === folded) return name;
  }
  return null;
}

export function requireUnreservedPath(path: string) {
  const reserved = reservedPathConflict(path);
  if (reserved) throw new Error(`${reserved} is a reserved project file. Choose another name.`);
}

export function requireHeldPath(path: string) {
  checkSources([[path, 0]]);
}

export function normalizeProjectPath(input: string): string | null {
  if (typeof input !== "string") return null;
  const trimmed = input.trim().replaceAll("\\", "/").replace(/^\/+/, "").replace(/\/+$/, "");
  if (trimmed.length > 240 || /[\0-\x1f]/.test(trimmed)) return null;
  return isRelativePath(trimmed) ? trimmed : null;
}

export function ancestorsOf(path: string): string[] {
  const parts = path.split("/").slice(0, -1);
  return parts.map((_, index) => parts.slice(0, index + 1).join("/"));
}

export function fileAncestor(files: Record<string, string>, path: string): string | null {
  for (const ancestor of ancestorsOf(path)) {
    const parent = existingFile(files, ancestor);
    if (parent) return parent;
  }
  return null;
}

export function createDirectory(tree: ProjectTree, input: string): ProjectTree {
  const path = requirePath(input);
  requireUnreservedPath(path);
  requireHeldPath(path);
  requireNoFile(tree.files, path);
  requireNoFileAncestor(tree.files, path);
  return { files: { ...tree.files }, directories: mergeDirectories(tree.directories, path), encodings: tree.encodings };
}

export function createFile(tree: ProjectTree, input: string, content = ""): ProjectTree {
  const path = requirePath(input);
  if (!optionalProtectedFiles.has(path)) requireUnreservedPath(path);
  requireHeldPath(path);
  requireNoFile(tree.files, path);
  const directory = existingDirectory([...tree.directories, ...directoriesForFiles(tree.files)], path);
  if (directory) throw new Error(`A directory already exists at ${directory}.`);
  requireNoFileAncestor(tree.files, path);
  const parent = path.includes("/") ? path.slice(0, path.lastIndexOf("/")) : "";
  return {
    files: { ...tree.files, [path]: content },
    directories: parent ? mergeDirectories(tree.directories, parent) : [...tree.directories].sort(),
    encodings: tree.encodings,
  };
}

export function pathContains(root: string, path: string): boolean {
  return path === root || path.startsWith(`${root}/`);
}

export function renamedPath(path: string, from: string, to: string): string {
  return pathContains(from, path) ? `${to}${path.slice(from.length)}` : path;
}

export function removePath(tree: ProjectTree, input: string): ProjectTree {
  const path = requirePath(input);
  const files = Object.fromEntries(Object.entries(tree.files).filter(([name]) => !pathContains(path, name)));
  return {
    files,
    directories: tree.directories.filter((name) => !pathContains(path, name)).sort(),
    encodings: keptEncodings(tree.encodings, files),
  };
}

export function directoriesForFiles(files: Record<string, string>): string[] {
  return [...new Set(Object.keys(files).flatMap(ancestorsOf))].sort();
}

function mergeDirectories(current: string[], path: string): string[] {
  return [...new Set([...current, ...ancestorsOf(path), path])].sort();
}

export function requireNoFile(files: Record<string, string>, path: string) {
  const existing = existingFile(files, path);
  if (existing) throw new Error(`A file already exists at ${existing}.`);
}

export function requireNoFileAncestor(files: Record<string, string>, path: string) {
  const blocking = fileAncestor(files, path);
  if (blocking) throw new Error(`${blocking} is a file, so it cannot contain ${path}.`);
}

export const invalidPathMessage = "Use a relative project path, without \".\" or \"..\" segments.";

export function requirePath(input: string, message = invalidPathMessage): string {
  const path = normalizeProjectPath(input);
  if (!path) throw new Error(message);
  return path;
}
