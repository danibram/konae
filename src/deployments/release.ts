import { parseFunctionSources, validateServerArtifact, type ServerArtifact } from "../kernel/functions";
import { cancelTransfers, McpError, type McpClient, type Transfer } from "../mcp/client";
import { checkArtifact, checkRelease, checkSourceUpload } from "../lib/size";
import { checkSourceFiles } from "../lib/source-rules";
import type { SourceFiles } from "../lib/source-files";
import { refusal } from "../kernel/refusal";
import { buildProjectEntries } from "../lib/build-project";
import type { DeploymentRecord } from "./manifest";

export type SchemaLoss = { table: string; column: string | null; sentence: string };

export type SchemaTransformation = {
  id: string;
  definitionSha256: string;
  before: string;
  after: string;
  statements: string[];
  maxRows: number;
  affectedRows: number;
  baselineSkipped: boolean;
};

export type SchemaChange = { statements: string[]; losses: SchemaLoss[]; confirmation: string | null; transformations?: SchemaTransformation[] };

export type ReleasePlan = { assets?: { files: number; bytes: number; sha256: string }; planId: string; projectId: string; expectedRevision: number; expectedSourcesRevision: number; expiresAt: number; schema?: SchemaChange; hostname?: string | null; url?: string | null; firstRelease?: boolean };

export type ConfirmSchema = (change: SchemaChange) => Promise<boolean>;

export class SchemaChangeDeclined extends Error {
  constructor(readonly change: SchemaChange) {
    const effects = [
      ...change.losses.map((loss) => loss.sentence),
      ...(change.transformations ?? []).filter((item) => !item.baselineSkipped).map((item) => `Transition ${item.id} would change ${item.affectedRows} rows, with a limit of ${item.maxRows}.`),
    ];
    super(`Nothing was published. ${effects.join(" ")} Confirm the plan to apply it.`);
    this.name = "SchemaChangeDeclined";
  }
}

export function sourceRevisionConflict(observed: number) {
  return refusal("sources.revision-conflict", `Sources changed since revision ${observed}. Run konae pull --dir <folder>, then publish again.`);
}

export type ProjectIdentity = { id: string; name: string; slug: string; manifest: Record<string, unknown> };

type CarriedFiles = { files: Record<string, string>; encodings?: Record<string, string> };

export type ReleaseContents = {
  assets?: Uint8Array;
  sources: SourceFiles & { directories?: string[] };
  visibility: unknown;
  artifact: CarriedFiles & { serverArtifact?: ServerArtifact };
  serverArtifact?: ServerArtifact;
  initialSignInMethods?: string[];
  initialSignupPolicy?: { mode: string; allowlist: string[]; passkeys?: boolean };
  initialModules?: Record<string, unknown>;
  contactEmail?: string;
  observedSourcesRevision?: number;
};

type ReleaseClient = Pick<McpClient, "call" | "upload" | "cancel">;
type ReleaseRequest = {
  project: ProjectIdentity;
  prepare: () => ReleaseContents | Promise<ReleaseContents>;
  onPlan?: (plan: ReleasePlan) => void;
  onApplying?: (plan: ReleasePlan) => void | Promise<void>;
  onCancelFailed?: (error: unknown) => void;
};

export type ReleaseReceipt<Receipt> = {
  planId: string;
  projectId: string;
  receipt: Receipt | null;
  sourcesRevision: number | null;
};

export async function readRelease<Receipt>(
  client: Pick<ReleaseClient, "call">,
  plan: Pick<ReleasePlan, "planId" | "projectId">,
) {
  const result = await client.call<ReleaseReceipt<Receipt>>("release_read", { projectId: plan.projectId, planId: plan.planId });
  if (result?.planId !== plan.planId || result.projectId !== plan.projectId) throw new Error("Release read-back returned a different plan.");
  if (result.receipt === null) return null;
  if (!result.receipt || result.sourcesRevision === null || !Number.isSafeInteger(result.sourcesRevision)) throw new Error("Release read-back returned an incomplete receipt.");
  return { receipt: result.receipt, sourcesRevision: result.sourcesRevision };
}

export class ReleaseOutcomeUnknown extends Error {
  constructor(readonly plan: ReleasePlan, cause: unknown) {
    super(`Release plan ${plan.planId} has no observed outcome. Check it with release_read before publishing again. ${cause instanceof Error ? cause.message : String(cause)}`, { cause });
    this.name = "ReleaseOutcomeUnknown";
  }
}

export type PublishedRelease<Receipt> = { plan: ReleasePlan; receipt: Receipt; sourcesRevision: number | null };

export type ReviewedBuild = { buildRef: string; candidateDigest: string; inputDigest: string; artifactDigest: string };
export type ReviewedReleasePlan = ReleasePlan & ReviewedBuild;
type ReviewedReceipt = DeploymentRecord & ReviewedBuild & { artifactVersion: string };
type ReviewClient = Pick<McpClient, "call">;
type ReviewRequest = {
  projectId: string;
  review: Omit<ReviewedBuild, "inputDigest"> & { inputDigest?: string };
  readCurrent: () => Promise<{ candidateDigest: string; observedSourcesRevision: number }>;
};
type ApplyReview = Pick<ReviewRequest, "readCurrent"> & {
  confirm: ConfirmSchema;
  onApplying?: (plan: ReviewedReleasePlan) => void | Promise<void>;
};

function isDigest(value: unknown): value is string {
  return typeof value === "string" && /^[a-f0-9]{64}$/.test(value);
}

export function isReviewedReleasePlan(plan: ReleasePlan): plan is ReviewedReleasePlan {
  return "buildRef" in plan && typeof plan.buildRef === "string" && Boolean(plan.buildRef.trim())
    && "candidateDigest" in plan && isDigest(plan.candidateDigest)
    && "inputDigest" in plan && isDigest(plan.inputDigest)
    && "artifactDigest" in plan && isDigest(plan.artifactDigest);
}

function requireReview(actual: ReviewedBuild, review: ReviewRequest["review"]) {
  if (!actual || typeof actual.buildRef !== "string" || !actual.buildRef.trim() || actual.buildRef !== review.buildRef
    || !isDigest(actual.candidateDigest) || actual.candidateDigest !== review.candidateDigest
    || !isDigest(actual.artifactDigest) || actual.artifactDigest !== review.artifactDigest
    || !isDigest(actual.inputDigest) || (review.inputDigest !== undefined && actual.inputDigest !== review.inputDigest)) {
    throw new Error("The release does not match the reviewed build reference and digests.");
  }
}

async function currentRevision(readCurrent: ReviewRequest["readCurrent"], candidateDigest: string) {
  const current = await readCurrent();
  if (current.candidateDigest !== candidateDigest) throw new Error("The draft or its settings changed. Build and review the current candidate before publishing.");
  if (!Number.isSafeInteger(current.observedSourcesRevision) || current.observedSourcesRevision < 0) throw new Error("Read the current project source revision before publishing.");
  return current.observedSourcesRevision;
}

export async function planReviewedProject(client: ReviewClient, { projectId, review, readCurrent }: ReviewRequest) {
  const { buildRef, candidateDigest, artifactDigest } = review;
  if (!buildRef?.trim() || !isDigest(candidateDigest) || !isDigest(artifactDigest)) throw new Error("Publishing requires the reviewed build reference, candidate digest and artifact digest.");
  const observedSourcesRevision = await currentRevision(readCurrent, candidateDigest);
  const plan = await client.call<ReviewedReleasePlan>("release_plan", {
    projectId, buildRef, candidateDigest, reviewedArtifactDigest: artifactDigest, observedSourcesRevision });
  requireReview(plan, review);
  if (plan.projectId !== projectId || typeof plan.planId !== "string" || !plan.planId.trim() || plan.expectedSourcesRevision !== observedSourcesRevision ||
    !Number.isSafeInteger(plan.expiresAt)) throw new Error("The release plan returned a different project, source revision or invalid expiry.");
  return plan;
}

export async function readReviewedRelease(client: ReviewClient, plan: ReviewedReleasePlan) {
  const observed = await readRelease<ReviewedReceipt>(client, plan);
  if (!observed) return null;
  const { receipt, sourcesRevision } = observed;
  requireReview(receipt, plan);
  if (sourcesRevision !== plan.expectedSourcesRevision + 1 || receipt.projectId !== plan.projectId
    || !receipt.id || !receipt.artifactVersion || !receipt.url) throw new Error("The confirmed release receipt has a different project, source revision or missing Deployment identity.");
  return { receipt, sourcesRevision };
}

async function observeAppliedPlan<Plan extends ReleasePlan, Receipt>(
  plan: Plan,
  observe: () => Promise<{ receipt: Receipt; sourcesRevision: number } | null>,
  applyError: unknown,
) {
  const observed = await observe().catch((error) => { throw new ReleaseOutcomeUnknown(plan, error); });
  if (observed) return { plan, ...observed };
  if (applyError instanceof McpError && applyError.toolFailure) throw applyError;
  throw new ReleaseOutcomeUnknown(plan, applyError);
}

export async function applyReviewedPlan(client: ReviewClient, plan: ReviewedReleasePlan, request: ApplyReview) {
  const confirmation = plan.schema?.confirmation;
  if (plan.schema && confirmation && !await request.confirm(plan.schema)) throw new SchemaChangeDeclined(plan.schema);
  if (await currentRevision(request.readCurrent, plan.candidateDigest) !== plan.expectedSourcesRevision) throw sourceRevisionConflict(plan.expectedSourcesRevision);
  await request.onApplying?.(plan);
  let applyError: unknown;
  try {
    await client.call("release_apply", { planId: plan.planId, ...(confirmation ? { confirmSchema: confirmation } : {}) });
  } catch (error) {
    applyError = error;
  }
  return observeAppliedPlan(plan, () => readReviewedRelease(client, plan), applyError ?? "Konae has no confirmed receipt for this plan yet.");
}

export async function publishReviewedProject(client: ReviewClient, request: ReviewRequest & ApplyReview) {
  const plan = await planReviewedProject(client, request);
  return applyReviewedPlan(client, plan, request);
}

export async function publishProject<Receipt>(client: ReleaseClient, request: ReleaseRequest & { confirm: ConfirmSchema }): Promise<PublishedRelease<Receipt>> {
  const { id, name, slug, manifest } = request.project;
  await client.call("project_create", { projectId: id, name, slug, manifest });
  const contents = await request.prepare();
  return withReleasePlan(client, contents, request, async (plan) => {
    const confirmation = plan.schema?.confirmation;
    if (plan.schema && confirmation && !await request.confirm(plan.schema)) throw new SchemaChangeDeclined(plan.schema);
    await request.onApplying?.(plan);
    try {
      const receipt = await client.call<Receipt>("release_apply", { planId: plan.planId, ...(confirmation ? { confirmSchema: confirmation } : {}) });
      return { plan, receipt, sourcesRevision: null };
    } catch (error) {
      return observeAppliedPlan(plan, () => readRelease<Receipt>(client, plan), error);
    }
  });
}

export async function planProject(client: ReleaseClient, request: ReleaseRequest) {
  const contents = await request.prepare();
  return withReleasePlan(client, contents, request, (plan) => ({ plan, observedSourcesRevision: contents.observedSourcesRevision }));
}

async function withReleasePlan<T>(client: ReleaseClient, contents: ReleaseContents, request: ReleaseRequest, usePlan: (plan: ReleasePlan) => T | Promise<T>): Promise<T> {
  const { project } = request;
  const { sources: source, visibility, artifact: built, serverArtifact: suppliedServer, initialSignupPolicy, initialModules, contactEmail, observedSourcesRevision } = contents;
  const { serverArtifact: builtServer, ...artifact } = built;
  const serverArtifact = suppliedServer ?? builtServer;
  validateServerArtifact(parseFunctionSources(source.files["functions.json"], source.files["crons.json"]), serverArtifact);
  const sources: SourceFiles & { directories: string[] } = {
    files: source.files,
    ...(source.encodings && Object.keys(source.encodings).length ? { encodings: source.encodings } : {}),
    directories: source.directories ?? [] };
  checkSourceFiles(sources);
  buildProjectEntries(source);
  checkArtifact(artifact);
  const identity = { id: project.id, name: project.name, slug: project.slug, manifest: project.manifest };
  const payload = new TextEncoder().encode(JSON.stringify({ project: identity, visibility, artifact, ...(serverArtifact ? { serverArtifact } : {}), ...(contents.initialSignInMethods ? { initialSignInMethods: contents.initialSignInMethods } : {}), ...(initialSignupPolicy ? { initialSignupPolicy } : {}), ...(initialModules ? { initialModules } : {}), ...(contactEmail ? { contactEmail } : {}) }));
  checkRelease(payload);
  const sourceBytes = new TextEncoder().encode(JSON.stringify(sources));
  checkSourceUpload(sourceBytes.length);
  const transfers: Transfer[] = [];
  let preserve = false;
  try {
    const sourcesTransfer = await client.upload(sourceBytes, project.id);
    transfers.push(sourcesTransfer);
    const releaseTransfer = await client.upload(payload, project.id);
    transfers.push(releaseTransfer);
    const assets = contents.assets && await client.upload(contents.assets, project.id, "assets");
    if (assets) transfers.push(assets);
    const plan = await client.call<ReleasePlan>("release_plan", {
      transferId: releaseTransfer.transferId, sourcesTransferId: sourcesTransfer.transferId, observedSourcesRevision,
      ...(assets && { assetsTransferId: assets.transferId }),
    });
    if (assets && plan.assets?.sha256 !== assets.sha256) throw Error("The release plan did not confirm the assets upload.");
    request.onPlan?.(plan);
    return await usePlan(plan);
  } catch (error) {
    preserve = error instanceof ReleaseOutcomeUnknown;
    throw error;
  } finally {
    if (!preserve) await cancelTransfers(client, transfers, (error) => request.onCancelFailed?.(error));
  }
}

export function describeSchemaChange(change: SchemaChange): string[] {
  const lines: string[] = [];
  if (change.losses.length) lines.push("This release changes the database and loses data:", ...change.losses.map((loss) => `  ${loss.sentence}`));
  if (change.transformations?.length) {
    lines.push("The Kernel applies these data transformations:");
    for (const transition of change.transformations) {
      const baseline = transition.baselineSkipped ? " SQL is skipped for the fresh database." : "";
      lines.push(`  ${transition.id} changes ${transition.affectedRows} ${transition.affectedRows === 1 ? "row" : "rows"} (limit ${transition.maxRows}).${baseline}`);
      lines.push(...transition.statements.map((statement) => `    ${statement};`));
    }
  }
  if (change.statements.length) {
    lines.push("The Kernel runs these schema statements in one transaction:", ...change.statements.map((statement) => `  ${statement};`));
  }
  return lines;
}
