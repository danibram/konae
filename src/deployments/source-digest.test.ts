import { describe, expect, test } from "bun:test";
import { sourceDigest } from "./source-digest";

type Case = { files: Record<string, string>; encodings?: Record<string, "base64">; digest: string };
const file: { cases: Case[] } = await Bun.file(new URL("../../kernel-rs/kernel/src/source-digest-cases.json", import.meta.url)).json();

describe("source digest", () => {
  test("every case in kernel-rs/kernel/src/source-digest-cases.json gets the Kernel's digest", async () => {
    expect(file.cases.length).toBeGreaterThan(0);
    expect(file.cases.some((item) => item.encodings)).toBe(true);
    for (const { files, encodings, digest } of file.cases) expect(await sourceDigest({ files, encodings })).toBe(digest);
  });

  test("the order files arrive in does not matter", async () => {
    const [first] = file.cases;
    const reversed = Object.fromEntries(Object.entries(first!.files).reverse());
    expect(await sourceDigest({ files: reversed })).toBe(first!.digest);
  });
});

import { cachedSourceDigest, freezeCandidate, inputDigest, type BuildProfile, type CandidateProject, type FrozenCandidate } from "./source-digest";
const fixture: {
  project: CandidateProject; scope: Pick<FrozenCandidate, "ownerId" | "baseRevision" | "modules">;
  profile: BuildProfile; sourceDigest: string; candidateDigest: string; inputDigest: string;
} = await Bun.file(new URL("../../kernel-rs/kernel/src/build-identity-case.json", import.meta.url)).json();

test("the web, CLI and Kernel hash the same candidate and both lock roots", async () => {
  const { project, scope, profile } = fixture;
  const snapshot = await freezeCandidate(project, scope);
  expect(snapshot.sourceDigest).toBe(fixture.sourceDigest);
  expect(snapshot.candidateDigest).toBe(fixture.candidateDigest);
  expect(await inputDigest(snapshot, profile)).toBe(fixture.inputDigest);
  expect((await freezeCandidate({ ...project, updatedAt: 12, directories: [...project.directories].reverse() }, { ...scope, baseRevision: 12 })).candidateDigest).toBe(snapshot.candidateDigest);
  for (const [field, value] of Object.entries(profile)) {
    const changed = { ...profile, [field]: typeof value === "string" ? `${value}-changed` : { ...value, version: "2" } };
    expect(await inputDigest(snapshot, changed)).not.toBe(fixture.inputDigest);
  }
});

test("permissions, settings, owner and declared directories belong to the candidate", async () => {
  const { project, scope } = fixture;
  for (const [next, context] of [
    [{ ...project, manifest: { ...project.manifest, visibility: "public" } }, scope],
    [{ ...project, initialSettings: undefined }, scope],
    [{ ...project, directories: [] }, scope],
    [{ ...project, files: { ...project.files, "functions.json": project.files["functions.json"].replace("authenticated", "anonymous") } }, scope],
    [project, { ...scope, modules: { files: { on: false } } }],
    [project, { ...scope, ownerId: "another-owner" }],
    [{ ...project, id: "another-project" }, scope],
  ] as const) {
    expect((await freezeCandidate(next, context)).candidateDigest).not.toBe(fixture.candidateDigest);
  }
});

test("freezing isolates edits during hashing and distinguishes identical bytes declared as text or binary", async () => {
  const { project, scope } = structuredClone(fixture);
  const freezing = freezeCandidate(project, scope);
  project.files["public/😀.bin"] = "abcd";
  scope.modules.files.on = false;
  const snapshot = await freezing;
  expect(snapshot.candidateDigest).toBe(fixture.candidateDigest);
  expect(snapshot.project.files["public/😀.bin"]).toBe("YWJj");
  expect(Object.isFrozen(snapshot.project.files)).toBe(true);
  const text = await freezeCandidate({ ...fixture.project, files: { ...fixture.project.files, "public/😀.bin": "abc" }, encodings: {} }, fixture.scope);
  expect(text.sourceDigest).toBe(snapshot.sourceDigest);
  expect(text.candidateDigest).not.toBe(snapshot.candidateDigest);
});

test("changing the encoding with the same files object invalidates the displayed source digest", async () => {
  const files = { logo: "YWJj" };
  expect(await cachedSourceDigest({ files })).not.toBe(await cachedSourceDigest({ files, encodings: { logo: "base64" } }));
  const project = structuredClone(fixture.project);
  const first = await freezeCandidate(project, fixture.scope);
  project.files["index.html"] = "";
  expect((await freezeCandidate(project, fixture.scope)).candidateDigest).not.toBe(first.candidateDigest);
});
