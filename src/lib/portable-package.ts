import { checkModuleChange, unrecordedSignupMode, validSignInMethods } from "./module-state";

export const packageFormat = "konae-package";
export const packageVersion = 1;

const mib = 1024 * 1024;

export const packageComponentLimits = {
  database: 256 * mib, identity: 64 * mib, files: 256 * mib, usage: 128 * mib } as const;

export type PackageComponentName = keyof typeof packageComponentLimits;

export const packageComponentFiles: Record<PackageComponentName, string> = {
  database: "database.sqlite", identity: "identity.sqlite", files: "files.tar", usage: "usage.sqlite" };

export type PackageContent = { name: PackageComponentName; size: number; sha256: string };

export type PackageManifest = {
  format: typeof packageFormat;
  version: typeof packageVersion;
  packageId: string;
  createdAt: number;
  deploymentId: string;
  projectId: string;
  visibility: "public" | "private";
  modules?: Record<string, { on?: boolean; [option: string]: unknown }>;
  signupPolicy?: { mode: "open" | "allowlist" | "invitation"; allowlist: string[]; passkeys?: boolean };
  signInMethods?: ("password" | "google" | "passkey")[];
  publishedRevision: number;
  artifactVersion?: string | null;
  released?: Record<string, unknown>;
  sourcesRevision?: number | null;
  contents: PackageContent[];
  excluded: string[];
  domain?: string;
  path?: { enabled: boolean; name?: string | null; acceptSharedOrigin?: boolean } | null;
};

export function checkPackageManifest(value: unknown): PackageManifest {
  if (!value || typeof value !== "object") throw new Error("This is not a Konae package manifest.");
  const manifest = value as Partial<PackageManifest> & Record<string, unknown>;
  if (manifest.format !== packageFormat) throw new Error("This is not a Konae package manifest.");
  if (manifest.version !== packageVersion) {
    throw new Error(`Package version ${String(manifest.version)} is not supported. This Kernel reads version ${packageVersion}.`);
  }
  if (manifest.visibility !== "public" && manifest.visibility !== "private") throw new Error("The package manifest has no valid visibility.");
  const path = manifest.path;
  if (path != null && (typeof path.enabled !== "boolean"
    || (path.name != null && typeof path.name !== "string")
    || (path.acceptSharedOrigin !== undefined && typeof path.acceptSharedOrigin !== "boolean"))) {
    throw Error("The package manifest has an invalid path address.");
  }
  if (manifest.signInMethods !== undefined || manifest.signupPolicy?.passkeys) {
    const refusal = checkModuleChange({
      rule: "passkeys", module: "auth",
      state: { on: manifest.modules?.auth?.on, signInMethods: manifest.signInMethods, signupPolicy: manifest.signupPolicy ?? { mode: unrecordedSignupMode(manifest.visibility) } },
    });
    if (refusal) throw Error(refusal.message);
    if (!manifest.signInMethods || !validSignInMethods(manifest.signInMethods)) throw Error("Module auth option signInMethods must be a sign-in-methods.");
    if (manifest.signInMethods.includes("passkey") && path?.enabled) {
      throw Error("Passkeys require an isolated app hostname.");
    }
  }
  if (!Array.isArray(manifest.contents)) throw new Error("The package manifest lists no database.");
  const seen = new Set<string>();
  for (const content of manifest.contents as unknown[]) {
    const { name, size, sha256 } = (content ?? {}) as Partial<PackageContent>;
    if (typeof name !== "string" || !Object.hasOwn(packageComponentLimits, name)) throw new Error(`Unknown package component ${String(name)}.`);
    if (seen.has(name)) throw new Error(`The manifest lists the ${name} component twice.`);
    seen.add(name);
    const limit = packageComponentLimits[name];
    if (!Number.isSafeInteger(size) || size! <= 0 || size! > limit) throw new Error(`The ${name} component is ${String(size)} bytes; its limit is ${limit} bytes.`);
    if (typeof sha256 !== "string" || !/^[0-9a-f]{64}$/.test(sha256)) throw new Error(`The ${name} component has no valid SHA-256 in the manifest.`);
  }
  if (!seen.has("database") && manifest.modules?.actions?.on !== false) throw new Error("The package manifest lists no database. This Kernel requires a database component for apps with actions on.");
  return manifest as PackageManifest;
}
