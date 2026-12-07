import { expect, test } from "bun:test";
import { McpError } from "../mcp/client";
import { publishReviewedProject, ReleaseOutcomeUnknown, SchemaChangeDeclined, type ReviewedReleasePlan } from "./release";

const projectId = "reviewed-app";
const review = { buildRef: "opaque", candidateDigest: "a".repeat(64), inputDigest: "b".repeat(64), artifactDigest: "c".repeat(64) };
const schema = { confirmation: "confirm-loss", statements: [], losses: [{ table: "notes", column: null, sentence: "Drops notes." }] };
const plan: ReviewedReleasePlan = { ...review, planId: "plan", projectId, expiresAt: Date.now() + 100_000, expectedRevision: 7, expectedSourcesRevision: 5, schema };
const receipt = { ...review, id: "deployment", projectId, url: "https://example.test", artifactVersion: "v6" };
const current = { candidateDigest: review.candidateDigest, observedSourcesRevision: 5 };
const request = { projectId, review, readCurrent: async () => current, confirm: async () => true };
const reads = { release_read: { planId: plan.planId, projectId, receipt, sourcesRevision: 6 }, project_inspect: { deployment: receipt, sourcesRevision: 6 } };

function destination(overrides: Record<string, unknown> = {}) {
  const calls: { name: string; args: object }[] = [];
  const replies: Record<string, unknown> = { release_plan: plan, release_apply: {}, ...reads, ...overrides };
  const client = {
    async call<T>(name: string, args: object = {}) {
      calls.push({ name, args });
      if (!(name in replies)) throw Error(`Unexpected ${name}`);
      if (replies[name] instanceof Error) throw replies[name];
      return replies[name] as T;
    },
  };
  return { client, calls };
}

test("publishes the selected reference, confirms schema and recovers its receipt after a lost response", async () => {
  const { client, calls } = destination({ release_apply: Error("disconnected") });
  expect(await publishReviewedProject(client, request)).toEqual({ plan, receipt, sourcesRevision: 6 });
  expect(calls).toEqual([
    { name: "release_plan", args: { projectId, buildRef: review.buildRef, candidateDigest: review.candidateDigest, reviewedArtifactDigest: review.artifactDigest, observedSourcesRevision: 5 } },
    { name: "release_apply", args: { planId: plan.planId, confirmSchema: schema.confirmation } },
    { name: "release_read", args: { projectId, planId: plan.planId } },
  ]);
});

for (const field of ["projectId", "buildRef", "candidateDigest", "inputDigest", "artifactDigest", "expectedSourcesRevision"] as const) {
  test(`refuses a swapped ${field} in the plan before apply`, async () => {
    const { client, calls } = destination({ release_plan: { ...plan, [field]: "d".repeat(64) } });
    await expect(publishReviewedProject(client, request)).rejects.toThrow();
    expect(calls.map(c => c.name)).toEqual(["release_plan"]);
  });
}

test("stops a stale selection before planning and a changed draft or revision during confirmation before apply", async () => {
  const { client, calls } = destination();
  const changed = { ...current, candidateDigest: "e".repeat(64) };
  await expect(publishReviewedProject(client, { ...request, readCurrent: async () => changed })).rejects.toThrow("draft");
  expect(calls).toBeEmpty();
  for (const replacement of [changed, { ...current, observedSourcesRevision: 6 }]) {
    let draft = current;
    await expect(publishReviewedProject(client, { ...request, confirm: async () => { draft = replacement; return true; }, readCurrent: async () => draft })).rejects.toThrow();
  }
  expect(calls.map(c => c.name)).toEqual(["release_plan", "release_plan"]);
});

test("declining a schema change leaves the plan unapplied", async () => {
  const { client, calls } = destination();
  await expect(publishReviewedProject(client, { ...request, confirm: async () => false })).rejects.toBeInstanceOf(SchemaChangeDeclined);
  expect(calls.map(c => c.name)).toEqual(["release_plan"]);
});

for (const [label, replies] of Object.entries({
  "missing receipt": { release_read: { ...reads.release_read, receipt: null, sourcesRevision: null } },
  "other receipt": { release_read: { ...reads.release_read, receipt: { ...receipt, artifactDigest: "d".repeat(64) } } },
})) {
  test(`retains the plan for recovery after a successful apply and ${label}`, async () => {
    const { client, calls } = destination(replies);
    const result = await publishReviewedProject(client, request).catch(error => error);
    expect(result).toBeInstanceOf(ReleaseOutcomeUnknown);
    expect(result.plan).toEqual(plan);
    expect(calls.filter(c => c.name === "release_apply")).toHaveLength(1);
  });
}

test("a confirmed receipt survives when the draft and Deployment advance", async () => {
  const { client, calls } = destination({
    project_inspect: { ...reads.project_inspect, sourcesRevision: 8, deployment: { ...receipt, artifactVersion: "v8" } },
  });
  expect(await publishReviewedProject(client, request)).toEqual({ plan, receipt, sourcesRevision: 6 });
  expect(calls.at(-1)?.name).toBe("release_read");
  expect(calls.some(call => call.name === "project_inspect")).toBe(false);
});

test("preserves the Kernel refusal once release_read confirms there is no receipt", async () => {
  const refusal = new McpError("Build policy changed.", 200, undefined, true);
  const { client, calls } = destination({ release_apply: refusal, release_read: { ...reads.release_read, receipt: null, sourcesRevision: null } });
  await expect(publishReviewedProject(client, request)).rejects.toBe(refusal);
  expect(calls.at(-1)?.name).toBe("release_read");
});
