import type { EditorDoor } from "../lib/editor-place";
import type { Motif } from "./project-motif";
import type { DesignChoice } from "../lib/templates/design";
import { lazy, Suspense, useEffect, useRef, useState } from "react";
import { ProjectDashboard } from "./ProjectDashboard";
import type { ProjectEntry } from "./project-list";
import type { OwnerSession } from "./owner-session";
import type { ProjectSources, ProjectMetadata } from "../lib/project-sources";
import { defaultTemplate, type TemplateId } from "../lib/templates/catalog";
import type { MiniAppProject } from "../lib/types";
import type { DeploymentReceipt } from "../deployments/client";
import { ownerStorage } from "../deployments/deployed-changes";
import { createAgentKeyStore } from "../agent/key-store";
import { defaultSessionConfig } from "../agent/catalog";
import { ToastRegion, type ToastItem } from "./ui";
import { createSavedProject, forgetCreatedDigest, writeDescribeDraft } from "./project-draft";

const LocalHistoryAttachmentDialog = lazy(() => import("./LocalHistoryAttachmentDialog").then((module) => ({ default: module.LocalHistoryAttachmentDialog })));

type Loaded = { projects: MiniAppProject[]; missing: ProjectMetadata[]; deployments: Record<string, DeploymentReceipt> };

export function ProjectListScreen({ ownerSession, sources, loaded, onProjectCreated, onProjectDeleted, onOpenProject, notice, onNotice }: {
  ownerSession: Extract<OwnerSession, { state: "signed-in" }>;
  sources: ProjectSources;
  loaded: Loaded;
  onProjectCreated: (project: MiniAppProject, entry: EditorDoor) => void;
  onProjectDeleted: (projectId: string) => void;
  onOpenProject: (projectId: string, entry: EditorDoor) => void;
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
  const modelConnected = Boolean(createAgentKeyStore(undefined, ownerSession.ownerId).getKey(defaultSessionConfig().provider));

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

  const openProject = (projectId: string, entry: EditorDoor = "preview") => {
    navigationVersion.current++;
    onOpenProject(projectId, entry);
  };
  const createProject = async (name: string, template: TemplateId | "scratch" = defaultTemplate, description?: string, design?: DesignChoice, motif?: Motif) => {
    const version = navigationVersion.current;
    try {
      const { project, entry, notice } = await createSavedProject(workspaceStorage, sources, projectsRef.current, name, template, description, design, motif);
      projectsRef.current = [...projectsRef.current, project];
      onProjectCreated(project, entry);
      if (notice) onNotice(notice);
      if (navigationVersion.current === version && window.location.pathname === "/") openProject(project.id, entry);
    } catch (cause) {
      onNotice(cause instanceof Error ? cause.message : String(cause));
    }
  };
  const deleteProject = async (item: ProjectEntry, name: string) => {
    await sources.deleteProject(item.id, name);
    projectsRef.current = projectsRef.current.filter((project) => project.id !== item.id);
    forgetCreatedDigest(workspaceStorage, item.id);
    writeDescribeDraft(workspaceStorage, item.id, "");
    onProjectDeleted(item.id);
  };

  const toast = (message: string) => {
    const id = Date.now() + Math.random();
    setToasts((current) => [...current, { id, tone: "success", message }]);
    window.setTimeout(() => setToasts((current) => current.filter((item) => item.id !== id)), 7000);
  };

  return <>
    <ProjectDashboard projects={loaded.projects} deployments={loaded.deployments} ownerSession={ownerSession} missing={loaded.missing} notice={attachmentError || notice} onDeleteProject={deleteProject} onOpenProject={openProject} onCreateProject={createProject} modelConnected={modelConnected} />
    {attachment !== null && <Suspense fallback={null}><LocalHistoryAttachmentDialog attachment={attachment} projects={loaded.projects} sources={sources} ownerId={ownerSession.ownerId} onClose={() => { (window as { konaeLocalAttachmentDismissed?: boolean }).konaeLocalAttachmentDismissed = true; setAttachment(null); }} onAttached={(conversationId) => {
      sessionStorage.removeItem("konae:local-history-attachment:v1"); setAttachment(null); toast(`Local history attached as conversation ${conversationId}. Its files remain a proposal checkpoint; saved sources were not changed.`);
    }} /></Suspense>}
    <ToastRegion toasts={toasts} onDismiss={(id) => setToasts((current) => current.filter((item) => item.id !== id))} />
  </>;
}
