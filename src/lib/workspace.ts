import type { DeploymentReceipt } from "../deployments/client";
import { cloneStarter } from "./starter";
import type { MiniAppProject } from "./types";

export type DeploymentIndex = Record<string, DeploymentReceipt>;
export type WorkspaceState = { projects: MiniAppProject[]; activeProjectId: string; deployments: DeploymentIndex };

const activeProjectKey = "konae:active-project";
const deploymentsKey = "konae:deployments";

export function loadWorkspaceState(storage: Pick<Storage, "getItem"> = localStorage): WorkspaceState {
  const deployments = readJson<DeploymentIndex>(storage.getItem(deploymentsKey)) ?? {};
  const legacyDeployment = readJson<DeploymentReceipt>(storage.getItem("konae:active-deployment"));
  if (legacyDeployment?.projectId && !deployments[legacyDeployment.projectId]) deployments[legacyDeployment.projectId] = withoutAccessCode(legacyDeployment);
  const project = cloneStarter();
  return { projects: [project], activeProjectId: storage.getItem(activeProjectKey) ?? project.id, deployments };
}

export function freeSlug(name: string, existing: readonly Pick<MiniAppProject, "slug">[]): string {
  const base = slugify(name) || "untitled-app";
  const used = new Set(existing.map((item) => item.slug));
  let slug = base;
  let suffix = 2;
  while (used.has(slug)) slug = `${base}-${suffix++}`;
  return slug;
}

export function createWorkspaceProject(name: string, existing: readonly MiniAppProject[]): MiniAppProject {
  const project = cloneStarter();
  const normalizedName = name.trim().slice(0, 80) || "Untitled app";
  return { ...project, id: `app_${crypto.randomUUID()}`, name: normalizedName, slug: freeSlug(normalizedName, existing), updatedAt: Date.now() };
}

export function resetWorkspaceProject(project: MiniAppProject): MiniAppProject {
  const seed = cloneStarter();
  return {
    ...seed, id: project.id, name: project.name, slug: project.slug, updatedAt: Date.now(),
    manifest: { ...seed.manifest, visibility: project.manifest.visibility },
  };
}

export function persistWorkspace(
  _projects: readonly MiniAppProject[],
  activeProjectId: string,
  deployments: DeploymentIndex,
  storage: Pick<Storage, "setItem"> = localStorage) { storage.setItem(activeProjectKey, activeProjectId);
  storage.setItem(deploymentsKey, JSON.stringify(Object.fromEntries(Object.entries(deployments).map(([projectId, deployment]) => [projectId, withoutAccessCode(deployment)]))));
}

function withoutAccessCode(deployment: DeploymentReceipt): DeploymentReceipt {
  return deployment;
}

function slugify(value: string) {
  return value.toLowerCase().normalize("NFD").replace(/[\u0300-\u036f]/g, "")
    .replace(/[^a-z0-9]+/g, "-").replace(/^-|-$/g, "").slice(0, 45);
}

function readJson<T>(value: string | null): T | null {
  if (!value) return null;
  try {
    return JSON.parse(value) as T;
  } catch {
    return null;
  }
}
