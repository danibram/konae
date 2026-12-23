import { describe, expect, test } from "bun:test";
import { checkPackageManifest, packageComponentLimits } from "./portable-package";

const manifest = () => ({
  format: "konae-package", version: 1, packageId: "p", createdAt: 1, deploymentId: "d", projectId: "app",
  visibility: "private", publishedRevision: 1, excluded: [], contents: [{ name: "database", size: 4096, sha256: "a".repeat(64) }] });

describe("package manifests", () => {
  test.each(["public", "private"])("a %s app can carry passkeys with Auth on", visibility => {
    const keys = { ...manifest(), visibility, signInMethods: ["passkey"], modules: { auth: { on: true } }, signupPolicy: { mode: "invitation" } };
    for (const signInMethods of [["password", "passkey"], ["password", "google", "passkey"]]) {
      expect(checkPackageManifest({ ...keys, signInMethods, signupPolicy: { mode: "invitation" } }).signInMethods).toEqual(signInMethods);
    }
    expect(checkPackageManifest(keys).signInMethods).toEqual(["passkey"]);
    for (const acceptSharedOrigin of [true, false]) {
      expect(() => checkPackageManifest({ ...keys, path: { enabled: true, acceptSharedOrigin } }))
        .toThrow("Passkeys require an isolated app hostname.");
    }
    for (const path of [{}, { enabled: 0 }, { enabled: false, name: 1 }, { enabled: false, acceptSharedOrigin: "yes" }]) {
      expect(() => checkPackageManifest({ ...keys, path })).toThrow("invalid path address");
    }
    expect(checkPackageManifest({ ...keys, path: { enabled: false } }).signInMethods).toEqual(["passkey"]);
    expect(checkPackageManifest({ ...manifest(), signInMethods: ["password"], path: { enabled: true } }).signInMethods).toEqual(["password"]);
    const implicit = { ...keys, signupPolicy: undefined };
    if (visibility === "public") expect(() => checkPackageManifest(implicit)).toThrow("set signup to invitation, or to open");
    else expect(checkPackageManifest(implicit).signInMethods).toEqual(["passkey"]);
    for (const change of [{ signupPolicy: { mode: "open" } }, { modules: {} }, { signInMethods: ["passkey", "google"] }]) {
      expect(() => checkPackageManifest({ ...keys, ...change })).toThrow("Turn on Auth to use passkeys. When passkeys are the only method, set signup to invitation, or to open with passkeys: true.");
    }
  });

  test("a package carries passkey signup only with open signup and passkeys", () => {
    const signupPolicy = { mode: "open", allowlist: [], passkeys: true };
    const app = { ...manifest(), modules: { auth: { on: true } }, signupPolicy };
    expect(checkPackageManifest({ ...app, signInMethods: ["passkey"] }).signupPolicy).toEqual(signupPolicy as never);
    for (const change of [{}, { signInMethods: ["password"] }, { signInMethods: ["password", "passkey"], signupPolicy: { ...signupPolicy, mode: "invitation" } }]) {
      expect(() => checkPackageManifest({ ...app, ...change })).toThrow("Turn on passkeys and set signup to open");
    }
  });

  test("accept version 1 with a database", () => {
    expect(checkPackageManifest(manifest()).contents[0].name).toBe("database");
  });

  test("a package without actions may omit its database", () => {
    const staticPackage = { ...manifest(), contents: [], modules: { actions: { on: false } } };
    expect(checkPackageManifest(staticPackage).contents).toEqual([]);
    expect(() => checkPackageManifest({ ...staticPackage, modules: {} })).toThrow("The package manifest lists no database. This Kernel requires a database component for apps with actions on.");
  });

  test("refuse what the Kernel refuses, with the Kernel's reason", () => {
    const cases: [string, (value: ReturnType<typeof manifest>) => unknown][] = [
      ["Package version 3 is not supported", (value) => ({ ...value, version: 3 })],
      ["Package version 2 is not supported", (value) => ({ ...value, version: 2 })],
      ["not a Konae package manifest", (value) => ({ ...value, format: "zip" })],
      ["Unknown package component secrets", (value) => ({ ...value, contents: [...value.contents, { name: "secrets", size: 1, sha256: "a".repeat(64) }] })],
      ["twice", (value) => ({ ...value, contents: [...value.contents, value.contents[0]] })],
      ["its limit is", (value) => ({ ...value, contents: [{ ...value.contents[0], size: packageComponentLimits.database + 1 }] })],
      ["its limit is", (value) => ({ ...value, contents: [...value.contents, { name: "identity", size: packageComponentLimits.identity + 1, sha256: "b".repeat(64) }] })],
      ["lists no database", (value) => ({ ...value, contents: [] })],
      ["no valid SHA-256", (value) => ({ ...value, contents: [{ ...value.contents[0], sha256: "A".repeat(64) }] })],
      ["no valid visibility", (value) => ({...value, visibility: "secret" })]];
    for (const [message, change] of cases) expect(() => checkPackageManifest(change(manifest()))).toThrow(message);
  });
});
