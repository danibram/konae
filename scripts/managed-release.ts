import { Database } from "bun:sqlite";
import { readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { mkdir, readFile } from "node:fs/promises";
import path from "node:path";
import { applyReviewedPlan, isReviewedReleasePlan, planReviewedProject, readReviewedRelease, ReleaseOutcomeUnknown, type ConfirmSchema, type ReviewedReleasePlan } from "../src/deployments/release";
import { freezeCandidate, type CandidateProject } from "../src/deployments/source-digest-identity";
import { normalizeManifest } from "../src/deployments/manifest";
import { SETTINGS_FILE, SOURCES_FOLDER, type AppSettings } from "../src/lib/app-folder";
import { McpError, type McpClient } from "../src/mcp/client";
import { settingsDigest } from "./settings-digest";
import { readAssets } from "./project-assets";
import { matchesSourceRevisionScope, sourceRevisionScope } from "./source-revision";
import { exportDirectories, readSourceTree, fingerprintSourceTree, type SourceTree } from "./source-tree";

type Client = Pick<McpClient, "call">;

type Inspection = { assets?: Record<string, string>; project: { id: string }; sourcesRevision: number; savedCandidateDigest?: string | null; deployment: { id: string } | null };

async function inspectManagedProject(client: Client, project: { id: string; name: string; slug: string; manifest: CandidateProject["manifest"] }, allowCreate: boolean, includeAssets: boolean, signal?: AbortSignal) {
  const projectId = project.id;
  const inspect = () => client.call<Inspection>("project_inspect", { projectId, includeSavedCandidate: true, ...(includeAssets && { includeAssets }) }, signal);
  try {
    return await inspect();
  } catch (error) {
    if (!(error instanceof McpError && error.toolFailure && error.message === "Project not found or access denied.")) throw error;
    if (!allowCreate) throw new Error("Open an existing project or sign in with read and an installation-wide write grant to create one.", { cause: error });
  }
  let creationError: unknown;
  try {
    const { id, ...metadata } = project;
    await client.call("project_create", { projectId: id, ...metadata }, signal);
  } catch (error) {
    creationError = error;
  }
  return inspect().catch(error => { throw creationError ?? error; });
}

export async function readManagedCandidate(
  root: string, client: Client, projectId: string | undefined, ownerId: string,
  options: { uploadAssets?: boolean; allowCreate?: boolean; signal?: AbortSignal; checkSources?: (source: SourceTree) => Promise<void>; installation?: string } = {},
) {
  const { installation } = options;
  const marker = installation ? readSourceRevision(path.join(root, ".konae/source-revision.json")) : undefined;
  const settings: AppSettings = JSON.parse(await readFile(path.join(root, SETTINGS_FILE), "utf8"));
  const { id, name, slug, visibility, modules: initialModules, signupPolicy, signInMethods, contactEmail } = settings;
  if (typeof id !== "string" || !id || projectId !== undefined && id !== projectId) throw Error("The app folder must name the project in konae.json.");
  const manifest = normalizeManifest({ ...settings.manifest, visibility });
  const source = await readSourceTree(path.join(root, SOURCES_FOLDER), settings.sourceEncodings);
  await options.checkSources?.(source);
  const observed = installation ? markerRevision(marker, installation, id) : undefined;
  const allowCreate = options.allowCreate === true && (observed === undefined || observed === -1);
  const assets = await readAssets(root);
  const inspected = await inspectManagedProject(client, { id, name, slug, manifest }, allowCreate, !!assets && !!options.uploadAssets, options.signal);
  if (inspected.project?.id !== id || inspected.deployment === undefined) throw Error("The project inspection returned a different project or omitted its Deployment.");
  const matches = observed === undefined || observed === inspected.sourcesRevision || observed === -1 && inspected.sourcesRevision === 0 && !inspected.deployment;
  let modules: NonNullable<CandidateProject["modules"]> = {};
  if (inspected.deployment) {
    const deploymentId = inspected.deployment.id;
    const reply = await client.call<{ projectId: string; modules: Record<string, { state: typeof modules[string] }> }>("modules_read", { projectId: deploymentId }, options.signal);
    if (reply.projectId !== deploymentId) throw Error("The module states belong to another Deployment.");
    modules = Object.fromEntries(Object.entries(reply.modules).map(([name, item]) => {
      if (typeof item.state?.on !== "boolean") throw Error(`The installation returned an incomplete state for module ${name}.`);
      return [name, item.state];
    }));
  }
  const initialSettings = { modules: initialModules, signupPolicy, signInMethods, contactEmail };
  const carriesInitialSettings = !inspected.deployment && Object.values(initialSettings).some(value => value !== undefined);
  const project: CandidateProject = {
    id, name, slug, updatedAt: 0, manifest,
    ...source, directories: exportDirectories(settings.directories, source) ?? [],
    ...(assets && { assetsDigest: assets.digest }),
    ...(carriesInitialSettings ? { initialSettings } : {}) };
  const candidate = await freezeCandidate(project, { ownerId, baseRevision: inspected.sourcesRevision, modules });
  if (!matches && inspected.savedCandidateDigest !== candidate.candidateDigest) {
    const mismatch = observed === -1 ? "This folder has no source revision for this installation and project."
      : `This folder is based on source revision ${observed}, but the installation is at revision ${inspected.sourcesRevision}.`;
    const recovery = inspected.deployment ? "Run konae pull before building or publishing."
      : "Open the saved draft in the editor and reconcile the changes there before the first publication.";
    throw Error(`${mismatch} ${recovery}`);
  }
  return { candidate, settings, source, assets, publishedAssets: inspected.assets };
}


export type ManagedReleaseSelection = { buildRef: string; reviewedArtifactDigest: string };
type LocalRequest = {
  root: string; installation: string; projectId: string; client: Client; review: ManagedReleaseSelection;
  warn: (message: string) => void; confirm: ConfirmSchema; planOnly?: boolean;
  productionRequirements?: (root: string, confirmation?: string | null) => Promise<string[]>;
};
type SourceMarker = ReturnType<typeof sourceRevisionScope> & Awaited<ReturnType<typeof fingerprintSourceTree>> & { settingsDigest: string; assetsDigest?: string };
type Pending = { plan: ReviewedReleasePlan; marker: SourceMarker };

function saveJson(file: string, value: unknown) {
  const staging = file + "." + crypto.randomUUID();
  try {
    writeFileSync(staging, JSON.stringify(value, null, 2), { mode: 0o600, flag: "wx" });
    renameSync(staging, file);
  } finally {
    rmSync(staging, { force: true });
  }
}

function readSourceRevision(markerPath: string): (Partial<ReturnType<typeof sourceRevisionScope>> & { sourcesRevision?: number }) | undefined {
  try {
    return JSON.parse(readFileSync(markerPath, "utf8")) ?? undefined;
  } catch (error) {
    if (error instanceof SyntaxError || (error instanceof Error && "code" in error && error.code === "ENOENT")) return undefined;
    throw error;
  }
}

function markerRevision(marker: ReturnType<typeof readSourceRevision>, installation: string, projectId: string): number {
  const revision = marker?.sourcesRevision;
  return matchesSourceRevisionScope(marker, installation, projectId) &&
    typeof revision === "number" && Number.isSafeInteger(revision) && revision >= 0 ? revision : -1;
}

export async function publishManagedLocal({ root, installation, projectId, client, review, warn, confirm, planOnly, productionRequirements }: LocalRequest) {
  const session = await client.call<{ ownerId: string; can: { publish: boolean; read: boolean } }>("session_inspect", {});
  if (!session.ownerId || !session.can?.read) throw Error("Reading a reviewed release needs read access on this installation.");
  const requirePublish = () => {
    if (!session.can.publish) throw Error("Reviewed publication needs publish access on this installation.");
  };
  const scope = sourceRevisionScope(installation, projectId);
  const stateDir = path.join(root, ".konae");
  const key = JSON.stringify([scope.installation, session.ownerId, projectId, review.buildRef, review.reviewedArtifactDigest]);
  const readFolder = () => readManagedCandidate(root, client, projectId, session.ownerId, { installation });
  const readCurrent = async () => {
    const { candidate } = await readFolder();
    return { candidateDigest: candidate.candidateDigest, observedSourcesRevision: candidate.baseRevision };
  };
  const prepare = async () => {
    requirePublish();
    const { candidate, settings, source, assets } = await readFolder();
    const { candidateDigest, baseRevision: observedSourcesRevision } = candidate;
    const plan = await planReviewedProject(client, {
      projectId, review: { buildRef: review.buildRef, artifactDigest: review.reviewedArtifactDigest, candidateDigest },
      readCurrent: async () => ({ candidateDigest, observedSourcesRevision }) });
    const marker = { ...scope, assetsDigest: assets?.digest, ...await fingerprintSourceTree(source), settingsDigest: settingsDigest(settings) };
    return { plan, marker, projectName: candidate.project.name };
  };
  if (planOnly) {
    const { plan, marker, projectName } = await prepare();
    return {
      target: { projectName, projectId, installation }, sourceDigest: marker.sourceDigest, artifactDigest: plan.artifactDigest,
      sourceRevision: { observed: plan.expectedSourcesRevision, planned: plan.expectedSourcesRevision },
      plan, expiresAt: new Date(plan.expiresAt).toISOString(),
      productionRequirements: await productionRequirements?.(root, plan.schema?.confirmation) ?? [] };
  }
  await mkdir(stateDir, { recursive: true, mode: 0o700 });
  const journal = new Database(path.join(stateDir, "managed-releases.sqlite"), { create: true });
  try {
    journal.exec("PRAGMA busy_timeout=2000");
    journal.exec("CREATE TABLE IF NOT EXISTS pending (review TEXT PRIMARY KEY, plan_id TEXT NOT NULL, record TEXT NOT NULL)");
    const previous = journal.query<{ record: string }, [string]>("SELECT record FROM pending WHERE review = ?").get(key);
    const { plan, marker }: Pending = previous ? JSON.parse(previous.record) : await prepare();
    if (!isReviewedReleasePlan(plan) || plan.projectId !== projectId || plan.buildRef !== review.buildRef || plan.artifactDigest !== review.reviewedArtifactDigest) throw Error("The pending plan belongs to a different reviewed build.");
    let observed = previous ? await readReviewedRelease(client, plan).catch(cause => { throw new ReleaseOutcomeUnknown(plan, cause); }) : null;
    const forget = () => journal.query("DELETE FROM pending WHERE review = ? AND plan_id = ?").run(key, plan.planId);
    if (!observed) {
      requirePublish();
      warn(`Publishing reviewed build ${plan.buildRef} with artifact digest ${plan.artifactDigest}.`);
      let applying = false;
      try {
        observed = await applyReviewedPlan(client, plan, {
          readCurrent, confirm,
          onApplying() {
            if (!previous) {
              const saved = journal.query("INSERT OR IGNORE INTO pending VALUES (?, ?, ?)").run(key, plan.planId, JSON.stringify({ plan, marker }));
              if (!saved.changes) throw Error("Another publish recorded a plan for this reviewed build. Run the same command to read its outcome.");
            }
            applying = true;
          } });
      } catch (error) {
        if (applying && error instanceof McpError && error.toolFailure) forget();
        throw error;
      }
    } else {
      warn(`Recovered release plan ${plan.planId} for reviewed build ${plan.buildRef}.`);
    }
    const { receipt, sourcesRevision } = observed;
    try {
      journal.transaction(() => {
        const markerPath = path.join(stateDir, "source-revision.json");
        if (markerRevision(readSourceRevision(markerPath), installation, projectId) <= sourcesRevision) {
          saveJson(path.join(stateDir, "published.json"), receipt);
          saveJson(markerPath, { ...marker, sourcesRevision });
        }
        forget();
      }).immediate();
    } catch (error) {
      warn(`The installation confirmed release ${plan.planId}. Its local records could not be saved in ${stateDir}. ${String(error)}`);
    }
    return { ...receipt, first: plan.firstRelease === true };
  } finally {
    journal.close();
  }
}
