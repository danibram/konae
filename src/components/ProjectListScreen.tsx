import { useEffect, useState } from "react";
import { ProjectDashboard } from "./ProjectDashboard";
import { useLoadingHold } from "./loading-hold";
import { BootShell } from "./BootShell";
import type { OwnerSession } from "./owner-session";
import { ProjectSources, type ProjectMetadata } from "../lib/project-sources";
import { createWorkspaceProject } from "../lib/workspace";
import { applyTemplate, defaultTemplate, type TemplateId } from "../lib/templates";
import { plainListProject } from "../lib/starter";
import { pushRoute } from "../lib/routing";
import type { MiniAppProject } from "../lib/types";
import type { DeploymentReceipt } from "../deployments/client";

type Loaded = { projects: MiniAppProject[]; missing: ProjectMetadata[]; deployments: Record<string, DeploymentReceipt> };

export function ProjectListScreen({ ownerSession }: { ownerSession: Extract<OwnerSession, { state: "signed-in" }> }) {
  const [sources] = useState(() => new ProjectSources(ownerSession.ownerId));
  const [loaded, setLoaded] = useState<Loaded | null>(null);
  const [error, setError] = useState("");
  const [notice, setNotice] = useState("");
  const booting = useLoadingHold(!loaded, { sinceNavigation: true });

  useEffect(() => {
    let active = true;
    void sources.load().then((value) => { if (active) setLoaded(value); }).catch((cause) => { if (active) setError(cause instanceof Error ? cause.message : String(cause)); });
    return () => { active = false; };
  }, [sources]);

  if (error) return <main className="platform-page"><div className="platform-main"><section className="platform-card"><h1>Platform unavailable</h1><p role="alert">Could not load projects. {error}</p><button onClick={() => window.location.reload()}>Try again</button></section></div></main>;
  if (!loaded || booting) return <BootShell ownerSession={ownerSession} />;

  const openProject = (projectId: string) => {
    pushRoute({ screen: "editor", projectId });
    window.dispatchEvent(new PopStateEvent("popstate"));
  };
  const createProject = (name: string, template: TemplateId | "scratch" = defaultTemplate, description?: string) => {
    const project = createWorkspaceProject(name, loaded.projects);
    const next = template === "scratch" ? plainListProject(project, description?.trim() ?? "") : applyTemplate(project, template);
    if (description?.trim()) {
      try { localStorage.setItem(`konae:owner:${encodeURIComponent(ownerSession.ownerId)}:describe-draft:${next.id}`, description.trim()); } catch { /* The app still opens when storage is unavailable. */ }
    }
    setNotice("Creating project…");
    void sources.save(next).then(() => openProject(next.id)).catch((cause) => setNotice(`Could not create the project. ${cause instanceof Error ? cause.message : String(cause)}`));
  };
  const deleteProject = async (item: ProjectMetadata, name: string) => {
    await sources.deleteProject(item.id, name);
    setLoaded((current) => current && ({ ...current, projects: current.projects.filter((project) => project.id !== item.id), missing: current.missing.filter((project) => project.id !== item.id), deployments: Object.fromEntries(Object.entries(current.deployments).filter(([id]) => id !== item.id)) }));
  };

  return <ProjectDashboard projects={loaded.projects} deployments={loaded.deployments} ownerSession={ownerSession} missing={loaded.missing} notice={notice} onDeleteMissing={deleteProject} onDeleteProject={deleteProject} onOpenProject={openProject} onCreateProject={createProject} />;
}
