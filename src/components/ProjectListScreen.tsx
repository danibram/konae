import { lazy, Suspense, useEffect, useRef, useState } from "react";
import { ProjectDashboard } from "./ProjectDashboard";
import type { OwnerSession } from "./owner-session";
import { ProjectSources, type ProjectMetadata } from "../lib/project-sources";
import { createWorkspaceProject } from "../lib/workspace";
import { defaultTemplate, type TemplateId } from "../lib/templates/catalog";
import { plainListProject } from "../lib/starter";
import type { MiniAppProject } from "../lib/types";
import type { DeploymentReceipt } from "../deployments/client";
import { ownerStorage } from "../deployments/deployed-changes";
import { cachedSourceDigest } from "../deployments/source-digest";
import { createAgentKeyStore } from "../agent/key-store";
import { defaultSessionConfig } from "../agent/catalog";
import { ToastRegion, type ToastItem } from "./ui";

const LocalHistoryAttachmentDialog = lazy(() => import("./LocalHistoryAttachmentDialog").then((module) => ({ default: module.LocalHistoryAttachmentDialog })));

type Loaded = { projects: MiniAppProject[]; missing: ProjectMetadata[]; deployments: Record<string, DeploymentReceipt> };

export function ProjectListScreen({ ownerSession, sources, loaded, onProjectCreated, onProjectDeleted, onOpenProject, notice, onNotice }: {
  ownerSession: Extract<OwnerSession, { state: "signed-in" }>;
  sources: ProjectSources;
  loaded: Loaded;
  onProjectCreated: (project: MiniAppProject, entry: "preview" | "agent" | "code") => void;
  onProjectDeleted: (projectId: string) => void;
  onOpenProject: (projectId: string, entry: "preview" | "agent" | "code") => void;
  notice: string;
  onNotice: (notice: string) => void;
}) {
  const [attachmentError, setAttachmentError] = useState("");
  const [attachment, setAttachment] = useState<unknown>(null);
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const navigationVersion = useRef(0);
  const projectsRef = useRef(loaded.projects);
  projectsRef.current = loaded.projects;
  const workspaceStorage = ownerStorage(ownerSession.ownerId);
  const modelConnected = Boolean(createAgentKeyStore(localStorage, ownerSession.ownerId).getKey(defaultSessionConfig().provider));

  useEffect(() => {
    try {
      const pending = sessionStorage.getItem("konae:local-history-attachment:v1");
      if (pending && !(window as { konaeLocalAttachmentDismissed?: boolean }).konaeLocalAttachmentDismissed) setAttachment(JSON.parse(pending));
    } catch { setAttachmentError("The local attachment handoff could not be read. Nothing was uploaded; return to /local and prepare it again."); }
  }, [ownerSession.ownerId]);
  useEffect(() => {
    const interruptPendingCreate = () => { navigationVersion.current++; };
    window.addEventListener("popstate", interruptPendingCreate);
    return () => window.removeEventListener("popstate", interruptPendingCreate);
  }, []);

  const openProject = (projectId: string, entry: "preview" | "agent" | "code" = "preview") => {
    navigationVersion.current++;
    onOpenProject(projectId, entry);
  };
  const createProject = (name: string, template: TemplateId | "scratch" = defaultTemplate, description?: string) => {
    void (async () => {
    const project = createWorkspaceProject(name, projectsRef.current);
    const next = template === "scratch"
      ? plainListProject(project, description?.trim() ?? "")
      : (await import("../lib/templates")).applyTemplate(project, template);
    if (description?.trim()) {
      try { workspaceStorage.setItem(`describe-draft:${next.id}`, description.trim()); } catch { /* The project can still open with its saved files. */ }
    }
    projectsRef.current = [...projectsRef.current, next];
    rememberCreatedDigest(workspaceStorage, next);
    const version = navigationVersion.current;
    void sources.save(next).then(() => {
      const entry = template === "scratch" || Boolean(description?.trim()) ? "agent" : "preview";
      onProjectCreated(next, entry);
      if (navigationVersion.current === version && window.location.pathname === "/") openProject(next.id, entry);
    }).catch((cause) => {
      projectsRef.current = projectsRef.current.filter((item) => item.id !== next.id);
      onNotice(`Could not create the project. ${cause instanceof Error ? cause.message : String(cause)}`);
      removeWorkspaceItem(workspaceStorage, `created-digest:${next.id}`);
      removeWorkspaceItem(workspaceStorage, `describe-draft:${next.id}`);
    });
    })().catch((cause) => onNotice(`Could not create the project. ${cause instanceof Error ? cause.message : String(cause)}`));
  };
  const deleteProject = async (item: ProjectMetadata, name: string) => {
    await sources.deleteProject(item.id, name);
    projectsRef.current = projectsRef.current.filter((project) => project.id !== item.id);
    removeWorkspaceItem(workspaceStorage, `created-digest:${item.id}`);
    removeWorkspaceItem(workspaceStorage, `describe-draft:${item.id}`);
    onProjectDeleted(item.id);
  };

  const toast = (message: string) => {
    const id = Date.now() + Math.random();
    setToasts((current) => [...current, { id, tone: "success", message }]);
    window.setTimeout(() => setToasts((current) => current.filter((item) => item.id !== id)), 7000);
  };

  return <>
    <ProjectDashboard projects={loaded.projects} deployments={loaded.deployments} ownerSession={ownerSession} missing={loaded.missing} notice={attachmentError || notice} onDeleteMissing={deleteProject} onDeleteProject={deleteProject} onOpenProject={openProject} onCreateProject={createProject} modelConnected={modelConnected} />
    {attachment !== null && <Suspense fallback={null}><LocalHistoryAttachmentDialog attachment={attachment} projects={loaded.projects} sources={sources} ownerId={ownerSession.ownerId} onClose={() => { (window as { konaeLocalAttachmentDismissed?: boolean }).konaeLocalAttachmentDismissed = true; setAttachment(null); }} onAttached={(conversationId) => {
      sessionStorage.removeItem("konae:local-history-attachment:v1"); setAttachment(null); toast(`Local history attached as conversation ${conversationId}. Its files remain a proposal checkpoint; saved sources were not changed.`);
    }} /></Suspense>}
    <ToastRegion toasts={toasts} onDismiss={(id) => setToasts((current) => current.filter((item) => item.id !== id))} />
  </>;
}

function rememberCreatedDigest(storage: ReturnType<typeof ownerStorage>, project: MiniAppProject) {
  try { storage.setItem(`created-digest:${project.id}`, "pending"); } catch { return; }
  void cachedSourceDigest(project).then((digest) => {
    try { if (storage.getItem(`created-digest:${project.id}`) === "pending") storage.setItem(`created-digest:${project.id}`, digest); } catch { /* The launch state remains available for this visit. */ }
  }, () => { try { storage.removeItem(`created-digest:${project.id}`); } catch { /* Storage may be unavailable. */ } });
}

function removeWorkspaceItem(storage: ReturnType<typeof ownerStorage>, key: string) {
  try { storage.removeItem(key); } catch { /* The remote delete already succeeded. */ }
}
