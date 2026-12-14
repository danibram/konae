import { saveMotif, type Motif } from "./project-motif";
import { styleTemplate, type DesignChoice } from "../lib/templates/design";
import { cachedSourceDigest } from "../deployments/source-digest";
import type { MiniAppProject } from "../lib/types";
import { ProjectCreationUnconfirmed, type ProjectSources } from "../lib/project-sources";
import { plainListProject } from "../lib/starter";
import type { TemplateId } from "../lib/templates/catalog";
import { createWorkspaceProject } from "../lib/workspace";

type DraftStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">;

const createdDigestKey = (projectId: string) => `created-digest:${projectId}`;
export const describeDraftKey = (projectId: string) => `describe-draft:${projectId}`;

export function readCreatedDigest(storage: Pick<DraftStorage, "getItem">, projectId: string): string | null {
  try { return storage.getItem(createdDigestKey(projectId)); } catch { return null; }
}

export function forgetCreatedDigest(storage: Pick<DraftStorage, "removeItem">, projectId: string): void {
  try { storage.removeItem(createdDigestKey(projectId)); } catch { return; }
}

export function rememberCreatedDigest(storage: DraftStorage, project: MiniAppProject): void {
  const key = createdDigestKey(project.id);
  try { storage.setItem(key, "pending"); } catch { return; }
  void cachedSourceDigest(project).then((digest) => {
    try { if (storage.getItem(key) === "pending") storage.setItem(key, digest); } catch { return; }
  }, () => forgetCreatedDigest(storage, project.id));
}

export function readDescribeDraft(storage: DraftStorage | undefined, projectId: string | undefined): string {
  if (!storage || !projectId) return "";
  try { return storage.getItem(describeDraftKey(projectId)) ?? ""; } catch { return ""; }
}

export function writeDescribeDraft(storage: DraftStorage | undefined, projectId: string | undefined, value: string): void {
  if (!storage || !projectId) return;
  try {
    if (value.trim()) storage.setItem(describeDraftKey(projectId), value);
    else storage.removeItem(describeDraftKey(projectId));
  } catch { return; }
}


export async function createSavedProject(
  storage: DraftStorage,
  sources: Pick<ProjectSources, "save">,
  projects: MiniAppProject[],
  name: string,
  template: TemplateId | "scratch", description?: string,
  design?: DesignChoice, motif?: Motif,
) {
  const base = createWorkspaceProject(name, projects);
  const described = description?.trim() ?? "";
  const project = template === "scratch"
    ? plainListProject(base, described) : (await import("../lib/templates")).applyTemplate(base, template);
  project.files = { ...project.files, "styles.css": styleTemplate(project.files["styles.css"]!, design) };
  if (described) writeDescribeDraft(storage, project.id, described);
  rememberCreatedDigest(storage, project);
  try {
    await sources.save(project);
  } catch (error) {
    if (error instanceof ProjectCreationUnconfirmed) throw error;
    forgetCreatedDigest(storage, project.id);
    writeDescribeDraft(storage, project.id, "");
    throw new Error(`Could not create the project. ${error instanceof Error ? error.message : String(error)}`, { cause: error });
  }
  const notice = motif && !saveMotif(storage, project.id, motif) ? "Project created. This browser could not save the icon." : "";
  return { project, notice, entry: template === "scratch" || described ? "agent" as const : "preview" as const };
}
