import { visibilityAfterDeploy } from "./manifest";
import type { MiniAppProject } from "../lib/types";
import type { DeploymentRecord } from "./manifest";

type Released = Pick<DeploymentRecord, "createdAt" | "releasedAt">;
type Compared = Pick<DeploymentRecord, "manifest" | "actions" | "sourceDigest"> & { projectName?: string };
type Draft = Pick<MiniAppProject, "files" | "manifest" | "metadataOnly"> & { name?: string };

export function releasedAt(deployment: Released): number {
  return deployment.releasedAt ?? deployment.createdAt;
}

export function ownerStorage(ownerId: string, storage?: Storage) {
  const key = (name: string) => `konae:owner:${encodeURIComponent(ownerId)}:${name}`;
  const store = () => storage === undefined ? localStorage : storage;
  return {
    getItem(name: string) {
      try { return store().getItem(key(name)); } catch { return null; }
    },
    setItem: (name: string, value: string) => store().setItem(key(name), value),
    removeItem: (name: string) => store().removeItem(key(name)) };
}

export function accessNotDeployed(project: Draft, deployment: Compared | null | undefined): boolean {
  if (!deployment) return false;
  if (project.metadataOnly) {
    const { visibility } = project.metadataOnly;
    return visibility !== undefined && visibilityAfterDeploy(deployment.manifest.visibility, visibility) !== deployment.manifest.visibility;
  }
  if (deployment.actions !== undefined) {
    const source = project.files["actions.json"];
    if (source === undefined) {
      try { if (Object.keys(JSON.parse(deployment.actions)?.actions ?? {}).length > 0) return true; } catch { return true; }
    } else if (source !== deployment.actions) return true;
  }
  return visibilityAfterDeploy(deployment.manifest.visibility, project.manifest.visibility) !== deployment.manifest.visibility;
}

export function sameAsDeployed(project: Draft, deployment: Compared | null | undefined, digest: string | null): boolean | null {
  if (!deployment) return null;
  if (accessNotDeployed(project, deployment)) return false;
  if (project.name && deployment.projectName && project.name !== deployment.projectName) return false;
  if (project.metadataOnly) digest = project.metadataOnly.sourceDigest ?? null;
  if (!deployment.sourceDigest || !digest) return null;
  return deployment.sourceDigest === digest;
}

export function changesNotDeployed(project: Draft, deployment: Compared | null | undefined, digest: string | null): boolean {
  return sameAsDeployed(project, deployment, digest) === false;
}
