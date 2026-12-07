import { describe, expect, test } from "bun:test";
import { freezeCandidate } from "../deployments/source-digest-identity";
import { starterProject } from "../lib/starter";
import { textFiles } from "../lib/source-files";
import type { MiniAppProject } from "../lib/types";
import { applyProposal, materializeScratch, mergeProposal } from "./apply";
import type { AgentProposal, CapsuleFiles } from "./contracts";

const capsule = (overrides: Partial<CapsuleFiles> = {}): CapsuleFiles => ({ ...starterProject.files, ...overrides });

const proposalFor = (files: CapsuleFiles, changedFiles: AgentProposal["changedFiles"], ok = true): AgentProposal => ({
  files,
  changedFiles,
  validation: { ok, errors: ok ? [] : [{ stage: "schema", message: "nope" }] },
});

describe("landing a proposal", () => {
  test("writes the changed files and leaves the rest of the Capsule alone", () => {
    const current = capsule();
    const proposed = capsule({ "styles.css": "/* agent */" });
    const merge = mergeProposal({ files: current }, proposalFor(proposed, ["styles.css"]));

    expect(merge.ok).toBe(true);
    expect(merge.ok && merge.files["styles.css"]).toBe("/* agent */");
    expect(merge.ok && merge.files["app.js"]).toBe(current["app.js"]);
  });

  test("an unvalidated or empty proposal is never written", () => {
    const current = capsule();
    const proposed = capsule({ "styles.css": "/* agent */" });
    expect(mergeProposal({ files: current }, proposalFor(proposed, ["styles.css"], false))).toEqual({ ok: false, reason: "unvalidated" });
    expect(mergeProposal({ files: current }, proposalFor(proposed, []))).toEqual({ ok: false, reason: "empty" });
    expect(mergeProposal({ files: current }, { files: proposed, changedFiles: ["styles.css"], validation: null }))
      .toEqual({ ok: false, reason: "unvalidated" });
  });

  test("refuses when a file the proposal did not change has moved since it was validated", () => {
    const seen = capsule({ "schema.sql": "CREATE TABLE IF NOT EXISTS tasks (id INTEGER, due_at INTEGER);" });
    const proposal = proposalFor({ ...seen, "actions.json": "{ \"version\": 1, \"actions\": {} }" }, ["actions.json"]);

    const handEdited = capsule({ "schema.sql": "CREATE TABLE IF NOT EXISTS tasks (id INTEGER);" });
    expect(mergeProposal({ files: handEdited }, proposal)).toEqual({ ok: false, reason: "drifted" });
    expect(mergeProposal({ files: seen }, proposal).ok).toBe(true);
  });

  test("distinguishes an empty file from an absent file outside the proposed changes", () => {
    const proposed = capsule({ "styles.css": "/* agent */", "empty.txt": "" });
    expect(mergeProposal({ files: capsule() }, proposalFor(proposed, ["styles.css"]))).toEqual({ ok: false, reason: "drifted" });
  });

  test("a hand edit to a file the proposal also changed is overwritten, not a drift", () => {
    const seen = capsule();
    const proposal = proposalFor(capsule({ "styles.css": "/* agent */" }), ["styles.css"]);
    const merge = mergeProposal({ files: capsule({ "styles.css": "/* by hand */" }) }, proposal);
    expect(merge.ok && merge.files["styles.css"]).toBe("/* agent */");
    expect(seen["styles.css"]).not.toBe("/* agent */");
  });
});

describe("Apply over a project that holds a file that is not text", () => {
  const png = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";
  const project: MiniAppProject = { ...starterProject, files: { ...starterProject.files, "public/logo.png": png }, encodings: { "public/logo.png": "base64" }, directories: ["public"] };

  test("keeps the file and its encoding when the agent changes a text file", () => {
    const proposed = { ...textFiles(project), "styles.css": "/* agent */" };
    const applied = applyProposal(project, proposalFor(proposed, ["styles.css"]), 7);
    expect(applied?.changedFiles).toEqual(["styles.css"]);
    expect(applied?.project.files["public/logo.png"]).toBe(png);
    expect(applied?.project.encodings).toEqual({ "public/logo.png": "base64" });
    expect(applied?.project.files["styles.css"]).toBe("/* agent */");
    expect(applied?.project.updatedAt).toBe(7);
  });

  test("drops the encoding when the agent writes text at the same path", () => {
    const proposed = { ...textFiles(project), "public/logo.png": "<svg/>" };
    const applied = applyProposal(project, proposalFor(proposed, ["public/logo.png"]));
    expect(applied?.project.files["public/logo.png"]).toBe("<svg/>");
    expect(applied?.project.encodings).toBeUndefined();
  });

  test("restores an encoded candidate by replacement or removal while retaining its bytes and encoding", () => {
    const candidatePng = "AQIDBA==";
    const replaced = applyProposal(project, {
      ...proposalFor({ ...textFiles(project), "public/logo.png": candidatePng }, ["public/logo.png"]),
      encodings: { "public/logo.png": "base64" },
    });
    expect(replaced?.project.files["public/logo.png"]).toBe(candidatePng);
    expect(replaced?.project.encodings).toEqual({ "public/logo.png": "base64" });

    const removed = applyProposal(project, {
      ...proposalFor(textFiles(project), ["public/logo.png"]),
      encodings: {},
    });
    expect(removed?.project.files["public/logo.png"]).toBeUndefined();
    expect(removed?.project.encodings).toBeUndefined();
  });

  test("compares a restored full source set with unchanged retained binaries", () => {
    const current: MiniAppProject = {
      ...project,
      files: { ...project.files, "public/current-only.bin": "AQIDBA==" },
      encodings: { "public/logo.png": "base64", "public/current-only.bin": "base64" },
    };
    const candidate = { ...textFiles(project), "public/logo.png": png };
    const applied = applyProposal(current, {
      ...proposalFor(candidate, ["public/current-only.bin"]),
      encodings: { "public/logo.png": "base64" },
    });
    expect(applied?.project.files["public/logo.png"]).toBe(png);
    expect(applied?.project.files["public/current-only.bin"]).toBeUndefined();
    expect(applied?.project.encodings).toEqual({ "public/logo.png": "base64" });
  });

  test("checks and applies encoding changes even when the file text is identical", () => {
    const files = { ...project.files, "styles.css": "/* agent */" };
    const undeclared = { ...proposalFor(files, ["styles.css"]), encodings: {} };
    expect(applyProposal(project, undeclared)).toBeNull();
    const declared = { ...undeclared, changedFiles: ["styles.css", "public/logo.png"] };
    const applied = applyProposal(project, declared);
    expect(applied?.project.files["public/logo.png"]).toBe(png);
    expect(applied?.project.encodings).toBeUndefined();
  });

  test("answers null when the merge refuses", () => {
    expect(applyProposal(project, proposalFor(textFiles(project), []))).toBeNull();
  });

  test("materializing a complete candidate twice preserves all explicit removals", () => {
    const base = { ...project, files: { ...project.files, "unused.txt": "delete this" } };
    const { "unused.txt": removed, ...texts } = textFiles(base);
    expect(removed).toBe("delete this");
    const scratch = { files: { ...texts, "empty.txt": "" } };
    const candidate = materializeScratch(base, scratch, ["unused.txt", "public/logo.png", "empty.txt"]);
    expect(candidate).toEqual({ files: scratch.files, encodings: {} });
    expect(materializeScratch(base, candidate)).toEqual(candidate);
    const applied = applyProposal(base, { ...proposalFor(candidate.files, ["unused.txt", "public/logo.png", "empty.txt"]), encodings: candidate.encodings });
    expect(applied?.project.files).toEqual(candidate.files);
  });

  test("two proposals on one saved revision produce different candidates", async () => {
    const base = { ...project, files: { ...project.files, "unused.txt": "delete this" } };
    const { "unused.txt": removed, ...texts } = textFiles(base);
    expect(removed).toBe("delete this");
    const scope = { ownerId: "fixture", baseRevision: 7, modules: {} };
    const a = applyProposal(base, proposalFor(texts, ["unused.txt", "public/logo.png"]));
    const b = applyProposal(base, proposalFor({ ...texts, "public/logo.png": png }, ["unused.txt", "public/logo.png"]));
    if (!a || !b) throw new Error("Both proposals must apply.");
    const deleted = await freezeCandidate(a.project, scope);
    const replaced = await freezeCandidate(b.project, scope);
    expect(deleted.baseRevision).toBe(replaced.baseRevision);
    expect(deleted.candidateDigest).not.toBe(replaced.candidateDigest);
    expect(deleted.project.files).not.toHaveProperty("public/logo.png");
    expect(replaced.project.files["public/logo.png"]).toBe(png);
    expect(replaced.project.encodings).toBeUndefined();
  });
});
