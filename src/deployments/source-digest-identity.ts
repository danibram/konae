import { checksum } from "../mcp/client";
import { byteOrder } from "../lib/size";
import { checkSourceFiles } from "../lib/source-rules";
import { sourceBytes, type SourceFiles } from "../lib/source-files";
import type { MiniAppProject } from "../lib/types";
import type { AppSettings } from "../lib/app-folder";

const encoder = new TextEncoder();
const nul = new Uint8Array([0]);

export async function sourceDigest(source: SourceFiles): Promise<string> {
  const parts: Uint8Array[] = [];
  for (const path of Object.keys(source.files).sort(byteOrder)) {
    const bytes = sourceBytes(source, path);
    parts.push(encoder.encode(path), nul, encoder.encode(String(bytes.length)), nul, bytes);
  }
  const all = new Uint8Array(parts.reduce((size, part) => size + part.length, 0));
  let offset = 0;
  for (const part of parts) {
    all.set(part, offset);
    offset += part.length;
  }
  return checksum(all);
}

export type CandidateProject = MiniAppProject & {
  initialSettings?: Pick<AppSettings, "modules" | "signupPolicy" | "signInMethods" | "contactEmail">;
};
type CandidateScope = { ownerId: string; baseRevision: number; modules: NonNullable<MiniAppProject["modules"]> };
export type FrozenCandidate = CandidateScope & { project: CandidateProject; projectId: string; sourceDigest: string; candidateDigest: string };

export type BuildProfile = {
  mode: string;
  installPolicy: unknown;
  recipeVersion: string;
  tools: Record<string, string>;
  imageDigest: string;
  architecture: string;
  libc: string;
};

function canonicalJson(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(",")}]`;
  if (value !== null && typeof value === "object") {
    const members = Object.entries(value).filter(([, child]) => child !== undefined).sort(([a], [b]) => byteOrder(a, b));
    return `{${members.map(([key, child]) => `${JSON.stringify(key)}:${canonicalJson(child)}`).join(",")}}`;
  }
  if (value === null || typeof value === "string" || typeof value === "boolean" ||
    typeof value === "number" && Number.isFinite(value) && (!Number.isInteger(value) || Number.isSafeInteger(value))) return JSON.stringify(value);
  throw new Error("Build identity requires JSON values and exact integers.");
}

function hashJson(value: unknown): Promise<string> {
  return checksum(encoder.encode(canonicalJson(value)));
}

function freezeTree<T>(value: T): T {
  if (value !== null && typeof value === "object") {
    for (const child of Object.values(value)) freezeTree(child);
    Object.freeze(value);
  }
  return value;
}

export async function freezeCandidate(project: CandidateProject, scope: CandidateScope): Promise<FrozenCandidate> {
  if (!scope.ownerId || !project.id || !Number.isSafeInteger(scope.baseRevision) || scope.baseRevision < 0) {
    throw new Error("Freezing a build requires the owner, project and observed source revision.");
  }
  const snapshot = structuredClone({ ...scope, project });
  const frozen = snapshot.project;
  checkSourceFiles(frozen);
  for (const [path, encoding] of Object.entries(frozen.encodings ?? {})) {
    if (encoding !== "base64" || !Object.hasOwn(frozen.files, path)) throw new Error(`Invalid source encoding for app/${path}.`);
  }
  const bytesDigest = await sourceDigest(frozen);
  const digest = await hashJson({
    v: 1, ownerId: snapshot.ownerId, projectId: frozen.id, name: frozen.name, slug: frozen.slug,
    sourceDigest: bytesDigest, encodings: frozen.encodings ?? {},
    directories: [...new Set(frozen.directories)].sort(byteOrder),
    manifest: frozen.manifest, modules: snapshot.modules, initialSettings: frozen.initialSettings,
  });
  return freezeTree({ ...snapshot, projectId: frozen.id, sourceDigest: bytesDigest, candidateDigest: digest });
}

export async function inputDigest(candidate: FrozenCandidate, profile: BuildProfile): Promise<string> {
  const fixed = structuredClone(profile);
  const paths = ["package-lock.json"];
  if (Object.hasOwn(candidate.project.files, "build.json")) paths.push("build/package-lock.json");
  const locks: Record<string, string> = {};
  for (const path of paths) {
    if (Object.hasOwn(candidate.project.files, path)) locks[path] = await checksum(sourceBytes(candidate.project, path));
  }
  return hashJson({ v: 1, candidateDigest: candidate.candidateDigest, profile: fixed, locks });
}
