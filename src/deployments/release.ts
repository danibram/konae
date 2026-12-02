import { parseFunctionSources, validateServerArtifact, type ServerArtifact } from "../kernel/functions";
import { McpError, type McpClient, type Transfer } from "../mcp/client";
import { checkArtifact, checkRelease, checkSourceUpload } from "../lib/size";
import { checkSourceFiles } from "../lib/source-rules";
import type { SourceFiles } from "../lib/source-files";
import { refusal } from "../kernel/refusal";
import { buildProjectEntries } from "../lib/build-project";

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

export type ReleasePlan = { planId: string; projectId: string; expectedRevision: number; expectedSourcesRevision: number; expiresAt: number; schema?: SchemaChange; hostname?: string | null; url?: string | null; firstRelease?: boolean };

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
  sources: SourceFiles & { directories?: string[] };
  visibility: unknown;
  artifact: CarriedFiles & { serverArtifact?: ServerArtifact };
  serverArtifact?: ServerArtifact;
  initialSignupPolicy?: { mode: string; allowlist: string[] };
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
      let observed;
      try {
        observed = await readRelease<Receipt>(client, plan);
      } catch (observation) {
        throw new ReleaseOutcomeUnknown(plan, observation);
      }
      if (observed) return { plan, ...observed };
      if (error instanceof McpError && error.toolFailure) throw error;
      throw new ReleaseOutcomeUnknown(plan, error);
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
    directories: source.directories ?? [],
  };
  checkSourceFiles(sources);
  buildProjectEntries(source);
  checkArtifact(artifact);
  const identity = { id: project.id, name: project.name, slug: project.slug, manifest: project.manifest };
  const payload = new TextEncoder().encode(JSON.stringify({ project: identity, visibility, artifact, ...(serverArtifact ? { serverArtifact } : {}), ...(initialSignupPolicy ? { initialSignupPolicy } : {}), ...(initialModules ? { initialModules } : {}), ...(contactEmail ? { contactEmail } : {}) }));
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
    const plan = await client.call<ReleasePlan>("release_plan", { transferId: releaseTransfer.transferId, sourcesTransferId: sourcesTransfer.transferId, observedSourcesRevision });
    request.onPlan?.(plan);
    return await usePlan(plan);
  } catch (error) {
    preserve = error instanceof ReleaseOutcomeUnknown;
    throw error;
  } finally {
    if (!preserve) for (const transfer of transfers) await client.cancel(transfer.transferId).catch((error: unknown) => request.onCancelFailed?.(error));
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
