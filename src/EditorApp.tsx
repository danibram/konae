import { hashForPlace, placeFromHash, type EditorDoor } from "./lib/editor-place";
import type { DesignChoice } from "./lib/templates/design";
import { previewSearchSource } from "./kernel/search-index";
import {
  Activity,
  BarChart3,
  ChevronDown,
  CircleAlert,
  Code2,
  Database,
  Download,
  ExternalLink,
  FileCode2,
  FilePlus2,
  FileJson2,
  FileText,
  FolderPlus,
  FolderOpen,
  FolderTree,
  Laptop,
  MoreHorizontal,
  PanelRightClose,
  PanelRightOpen,
  Pencil,
  Play,
  RefreshCw,
  Rocket,
  RotateCcw,
  Search,
  Settings2,
  ShieldCheck,
  Smartphone, Sparkles, Trash2, UserRound, Wifi } from "lucide-react";
import { lazy, Suspense, useEffect, useMemo, useRef, useState, type ReactNode } from "react";
import { BACKGROUND_CONTEXT } from "@earendil-works/chord/context";
import { PROVIDERS, defaultSessionConfig } from "./agent/catalog";
import { applyProposal, materializeScratchProject } from "./agent/apply";
import type { AgentProposal, AgentSessionConfig } from "./agent/contracts";
import type { KonaeAgentHandle, KonaeAgentOptions, PlatformConfirmation, PublishOutcome } from "./agent/harness";
import { createAgentKeyStore } from "./agent/key-store";
import { Alert, Button, Dialog, IconButton, LoadingBlock, Menu, TabBar, ToastRegion, type MenuItem, type TabBarItem, type ToastItem } from "./components/ui";
import { ExportAppDialog } from "./components/ExportAppDialog";
import { PreviewActorPicker } from "./components/PreviewActorPicker";
import type { InitialAccess } from "./components/app-access";
import { PreviewBuildNotice } from "./components/PreviewBuildNotice";
import { AppStatus, UndeployedMarker } from "./components/AppStatus";
import { accessNotDeployed, ownerStorage, releasedAt, sameAsDeployed } from "./deployments/deployed-changes";
import { useSourceDigest } from "./deployments/source-digest";
import { BuildConsole } from "./components/BuildConsole";
import { InitialBuildSettings } from "./components/InitialBuildSettings";
import type { CandidateProject } from "./deployments/source-digest-identity";
import { freezeEditorCandidate, useProjectBuilds } from "./components/useProjectBuilds";
import { buildAgentClient, observeBuildEffect } from "./mcp/build-agent-client";
import { DeleteProjectDialog } from "./components/DeleteProjectDialog";
import type { FirstAccessChoice } from "./components/app-access";
import { ProjectCrumb } from "./components/ProjectCrumb";
import { switcherProjects, type ProjectEntry } from "./components/project-list";
import { suggestedChanges } from "./components/agent-suggestions";
import "./components/workbench.css";
import { AgentPanel } from "./components/AgentPanel";
import type { SettingsSection } from "./components/settings-sections";
import { proposalPreviewProject, type ProposalPreview } from "./components/proposal-preview";
import { AgentSettingsModal } from "./components/AgentSettingsModal";
import { useAgentThread } from "./components/useAgentThread";
import { createSavedProject, forgetCreatedDigest, readCreatedDigest } from "./components/project-draft";
import { focusPanelTab, WorkbenchLayout, type PanelRender } from "./components/WorkbenchLayout";
import { stageLayout, type LayoutState, type PanelId } from "./ui/layout";
import { inTextEntry, shortcutFor } from "./ui/shortcuts";
import { QueryReviewDialog, useQueryReview } from "./components/QueryReviewDialog";
import { DeployDialog } from "./components/DeployDialog";
import { SchemaChangeDialog } from "./components/SchemaChangeDialog";
import { isReviewedReleasePlan, publishReviewedProject, readRelease, readReviewedRelease, ReleaseOutcomeUnknown, SchemaChangeDeclined, type PublishedRelease, type SchemaChange } from "./deployments/release";
import { SourceEditor, type SourcePosition } from "./components/SourceEditor";
import { ExplorerTree } from "./components/ExplorerTree";
import { ActionContractView } from "./components/ActionContractView";
import { useActionContract } from "./components/useActionContract";
import { ACTION_CONTRACT_MARKDOWN } from "./lib/action-contract";
import { isSignedOutError, ownerInitials, platformAccessHref, type OwnerSession } from "./components/owner-session";
import { heldLazy } from "./components/held-lazy";
import { filesUnder, renamePath } from "./components/project-tree";
import { usePreviewProblems } from "./components/usePreviewProblems";
import type { Motif } from "./components/project-motif";
import { ProjectDashboard } from "./components/ProjectDashboard";
import { NotFound } from "./components/NotFound";
import { deployProject, HostedDatabaseClient, readModuleStates, type DeploymentReceipt } from "./deployments/client";
import { isUnanswered, McpError, observeAgentCall, platformMcp, type AgentExecution } from "./mcp/client";
import { checkFunctionCandidate } from "./mcp/function-candidate";
import type { DurableEffectReceipt } from "./agent/durable-storage";
import { readReleaseFacts } from "./deployments/release-facts";
import type { DeploymentVisibility, RuntimeActionAccess } from "./deployments/manifest";
import { emptyActionSource, parseServerActionSource } from "./kernel/actions";
import { parseRoute, pushRoute } from "./lib/routing";
import { formRules } from "./components/template-access";
import { defaultTemplate, type TemplateId } from "./lib/templates";
import { cloneStarter } from "./lib/starter";
import type { MiniAppProject } from "./lib/types";
import { changedSourcePaths, isEncoded, sourceBytes, textFiles, type SourceFiles } from "./lib/source-files";
import { formatBytes } from "./lib/usage";
import { createDirectory, createFile, normalizeProjectPath, pathContains, protectedProjectPaths, removePath, renamedPath } from "./lib/project-files";
import { actionReadout, refusedSpot } from "./components/action-readiness";
import { message as errorText } from "./components/access-requests";
import { loadWorkspaceState, freeSlug, persistWorkspace, resetWorkspaceProject } from "./lib/workspace";
import { isRevisionConflict, ProjectSources, sameProjectSourceFiles, SaveSupersededError, type ProjectMetadata } from "./lib/project-sources";
import { forgetSettingsDrafts, hasSettingsDrafts } from "./components/settings-drafts";
import { createPreviewDocument } from "./runtime/preview";
import { buildPreviewProject, buildProjectInBrowser, previewBuildReason } from "./runtime/browser-build";
import { useRuntimeBridge } from "./runtime/useRuntimeBridge";
import { previewHostSource, ProposalHostLifecycle, RECOVERED_PREVIEW_RESET_NOTICE } from "./runtime/proposal-host";

const WhatHappenedView = heldLazy(() => import("./components/WhatHappenedView").then((module) => module.WhatHappenedView));
const CapabilityWorkspace = heldLazy(() => import("./components/CapabilityWorkspace").then((module) => module.CapabilityWorkspace));
const SettingsWorkspace = heldLazy(() => import("./components/SettingsWorkspace").then((module) => module.SettingsWorkspace));
const DurableHistoryDialog = lazy(() => import("./components/DurableHistoryDialog").then((module) => ({ default: module.DurableHistoryDialog })));
const LocalHistoryAttachmentDialog = lazy(() => import("./components/LocalHistoryAttachmentDialog").then((module) => ({ default: module.LocalHistoryAttachmentDialog })));

type EditorFile = string;
type SaveFailure = { text: string; unanswered: boolean };
type StagedRecoveryReview = { checkpointId: string; reason: string; files: Array<{ path: string; base?: string; candidate?: string }> };

function stagedCheckpointDiff(base: SourceFiles, scratch: SourceFiles) {
  return changedSourcePaths(base, scratch).sort().map((path) => ({
    path,
    ...(Object.hasOwn(base.files, path) ? { base: base.files[path] } : {}),
...(Object.hasOwn(scratch.files, path) ? { candidate: scratch.files[path] } : {}) }));
}

const knownFileMeta: Record<string, { label: string; icon: typeof FileText; language: string }> = {
  "index.html": { label: "index.html", icon: FileCode2, language: "HTML" },
  "styles.css": { label: "styles.css", icon: FileText, language: "CSS" },
  "app.js": { label: "app.js", icon: FileJson2, language: "JAVASCRIPT" },
  "schema.sql": { label: "SQL", icon: Database, language: "SQL" },
  "actions.json": { label: "actions.json", icon: ShieldCheck, language: "SERVER ACTIONS" } };

type PublicationReadback = {
  observed: { receipt: DeploymentReceipt; sourcesRevision: number } | null;
  message: string;
  readBack: (initial?: boolean) => Promise<void>;
};

export function EditorApp({ ownerSession, refreshOwnerSession, sources, loaded, initialEntry, workspaceNotice, onWorkspaceNotice }: {
  ownerSession: Extract<OwnerSession, { state: "signed-in" }>;
  refreshOwnerSession: () => void;
  sources: ProjectSources;
  loaded: Awaited<ReturnType<ProjectSources["load"]>>;
  initialEntry: PanelId;
  workspaceNotice: string;
  onWorkspaceNotice: (notice: string) => void;
}) {
  return <WorkspaceApp ownerSession={ownerSession} refreshOwnerSession={refreshOwnerSession} sources={sources} loaded={loaded} initialEntry={initialEntry} workspaceNotice={workspaceNotice} onWorkspaceNotice={onWorkspaceNotice} />;
}

function WorkspaceApp({ ownerSession, refreshOwnerSession, sources, loaded, initialEntry, workspaceNotice, onWorkspaceNotice }: { ownerSession: Extract<OwnerSession, { state: "signed-in" }>; refreshOwnerSession: () => void; sources: ProjectSources; loaded: { projects: MiniAppProject[]; missing: ProjectMetadata[]; deployments: Record<string, DeploymentReceipt> }; initialEntry: PanelId; workspaceNotice: string; onWorkspaceNotice: (notice: string) => void }) {
  const workspaceStorage = useMemo(() => ownerStorage(ownerSession.ownerId), [ownerSession.ownerId]);
  const [initialWorkspace] = useState(() => {
    const cached = loadWorkspaceState(workspaceStorage);
    return { projects: loaded.projects, deployments: loaded.deployments, activeProjectId: loaded.projects.some((item) => item.id === cached.activeProjectId) ? cached.activeProjectId : loaded.projects[0]?.id ?? "" };
  });
  const [missing, setMissing] = useState(loaded.missing);
  const [projects, setProjects] = useState(initialWorkspace.projects);
  const [deployments, setDeployments] = useState(initialWorkspace.deployments);
  const loadedWorkspaceRef = useRef(loaded);
  useEffect(() => {
    const previous = loadedWorkspaceRef.current;
    if (previous !== loaded) {
      const previousIds = new Set(previous.projects.map((item) => item.id));
      const loadedIds = new Set(loaded.projects.map((item) => item.id));
      const added = loaded.projects.filter((item) => !previousIds.has(item.id));
      const removed = new Set(previous.projects.filter((item) => !loadedIds.has(item.id)).map((item) => item.id));
      if (added.length || removed.size) setProjects((current) => [...current.filter((item) => !removed.has(item.id)), ...added.filter((item) => !current.some((existing) => existing.id === item.id))]);
      setMissing(loaded.missing);
      setDeployments((current) => ({ ...current, ...loaded.deployments }));
      loadedWorkspaceRef.current = loaded;
    }
  }, [loaded]);
  const [project, setProject] = useState(() => initialWorkspace.projects.find((item) => item.id === initialWorkspace.activeProjectId) ?? initialWorkspace.projects[0] ?? cloneStarter());
  const [previewProject, setPreviewProject] = useState<MiniAppProject | null>(null);
  const appliedPreview = previewProject?.id === project.id ? previewProject : null;
  const [loadingProjectId, setLoadingProjectId] = useState("");
  const [projectLoadError, setProjectLoadError] = useState("");
  const [previewEpoch, setPreviewEpoch] = useState(0);
  const [previewFailure, setPreviewFailure] = useState<{ projectId: string; reason: string; detail: string } | null>(null);
  const [route, setRoute] = useState(() => {
    const requested = parseRoute(window.location.pathname);
    if (requested.screen !== "editor" || loaded.projects.some((item) => item.id === requested.projectId)) return requested;
    if (loaded.missing.some((item) => item.id === requested.projectId)) return requested;
    return { screen: "not-found" as const, what: "project" as const, path: window.location.pathname };
  });
  const screen = route.screen;
  const [activeFile, setActiveFile] = useState<EditorFile>("app.js");
  const [selectedPath, setSelectedPath] = useState("app.js");
  const [treeEdit, setTreeEdit] = useState<{ kind: "file" | "folder" | "rename"; path: string; error?: string } | null>(null);
  const [pendingDelete, setPendingDelete] = useState<string | null>(null);
  const [resetOpen, setResetOpen] = useState(false);
  const [viewport, setViewport] = useState<"desktop" | "mobile">("desktop");
  const [deployOpen, setDeployOpen] = useState(false);
  const [deployment, setDeployment] = useState<DeploymentReceipt | null>(null);
  const [databaseChoice, setDatabaseTarget] = useState<"local" | "deployed" | null>(null);
  const [firstAccessChoice, setFirstAccessChoice] = useState<{ key: string; value: FirstAccessChoice } | null>(null);
  const [deleteOpen, setDeleteOpen] = useState(false);
  const [settingsSection, setSettingsSection] = useState<SettingsSection>(() => placeFromHash(window.location.hash)?.section ?? "general");
  const [inviteFocus, setInviteFocus] = useState(0);
  const [confirmExport, setConfirmExport] = useState(false);
  const [exporting, setExporting] = useState(false);
  const [publishing, setPublishing] = useState(false);
  const [deployError, setDeployError] = useState("");
  const [deployErrorCode, setDeployErrorCode] = useState<string | undefined>();
  const [schemaChange, setSchemaChange] = useState<{ change: SchemaChange; resolve: (confirmed: boolean) => void } | null>(null);
  const [saved, setSaved] = useState(true);
  const [storageError, setStorageError] = useState("");
  const [saveFailures, setSaveFailures] = useState<Readonly<Record<string, SaveFailure>>>({});
  const [conflictedProject, setConflictedProject] = useState("");
  const [operationError, setOperationError] = useState("");
  const [staleRecoveryReview, setStaleRecoveryReview] = useState<StagedRecoveryReview | null>(null);
  const [restoredProposalReview, setRestoredProposalReview] = useState<{ sourceRevision: number; files: Array<{ path: string; base?: string; candidate?: string }>; provenance: { parentConversationId: string; parentCheckpointId: string; parentSequence: number } } | null>(null);
  const [durableApplyBlocked, setDurableApplyBlocked] = useState(false);
  const [durableHistoryOpen, setDurableHistoryOpen] = useState(false);
  const [localAttachment, setLocalAttachment] = useState<unknown>(null);
  const [pendingDurableContinue, setPendingDurableContinue] = useState("");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [domainVersion, setDomainVersion] = useState(0);
  const [platformConfirmation, setPlatformConfirmation] = useState<PlatformConfirmation | null>(null);
  const resolvePlatformConfirmation = useRef<((approved: boolean) => void) | null>(null);
  const agentPublishRequest = useRef<{ callId: string; shared: boolean; resolve: (outcome: PublishOutcome) => void } | null>(null);
  const pendingPublications = useRef(new Map<string, PublicationReadback>());
  const deploymentsRef = useRef(deployments);
  deploymentsRef.current = deployments;
  const [agent, setAgent] = useState<KonaeAgentHandle | null>(null);
  const [agentSession, setAgentSession] = useState<AgentSessionConfig>(defaultSessionConfig);
  const [threadResetToken, setThreadResetToken] = useState(0);
  const { reviewQuery, dialog: queryDialog } = useQueryReview(ownerSession.ownerId, project.id, threadResetToken);
  const [keyVersion, setKeyVersion] = useState(0);
  const agentRef = useRef<KonaeAgentHandle | null>(null);
  const agentLoad = useRef<Promise<KonaeAgentHandle | null> | null>(null);
  const durableRecoveryRef = useRef(false);
  const recoveredProposalRef = useRef(false);
  const durableSourceRevisionRef = useRef<number | null>(null);
  const stagedParentCheckpointRef = useRef<string | null>(null);
  const stagedParentConversationRef = useRef<string | null>(null);
  const stagedRestoreSeedRef = useRef<{ messages: unknown[]; candidate: Record<string, string>; encodings?: Record<string, "base64">; sourceRevision: number; provenance: { parentConversationId: string; parentCheckpointId: string; parentSequence: number } } | null>(null);
  const restoreInFlightRef = useRef(false);
  const projectRef = useRef(project);
  const ownerSessionRef = useRef(ownerSession);
  ownerSessionRef.current = ownerSession;
  const hostLifecycleRef = useRef<{ projectId: string; lifecycle: ProposalHostLifecycle } | null>(null);
  if (hostLifecycleRef.current?.projectId !== project.id) {
    hostLifecycleRef.current = {
      projectId: project.id,
      lifecycle: new ProposalHostLifecycle(project.id, previewHostSource(project, previewSearchSource(project))) };
  }
  const hostLifecycle = hostLifecycleRef.current.lifecycle;
  useEffect(() => hostLifecycle.retain(), [hostLifecycle]);
  useEffect(() => {
    if (!appliedPreview) return;
    void hostLifecycle.updateAppliedSource(previewHostSource(appliedPreview, previewSearchSource(appliedPreview)));
  }, [hostLifecycle, appliedPreview?.files["schema.sql"], appliedPreview?.files["actions.json"], appliedPreview?.files["search.json"], appliedPreview?.modules?.search?.on, appliedPreview?.modules?.files?.fileAccess]);
  const workspaceRef = useRef({ projects, project, deployments, publishing });
  const synchronized = useRef(new Map(loaded.projects.map((item) => [item.id, JSON.stringify(item)])));
  const serverSnapshots = useRef(new Map(loaded.projects.map((item) => [item.id, JSON.stringify(item)])));
  function recordSavedSnapshot(saved: MiniAppProject) {
    const snapshot = JSON.stringify(saved);
    synchronized.current.set(saved.id, snapshot);
    serverSnapshots.current.set(saved.id, snapshot);
  }

  const conflictedRevision = useRef<{ projectId: string; revision: number } | null>(null);
  const previewBuildVersion = useRef(0);
  const workspaceGeneration = useRef(0);
  const projectSelectionVersion = useRef(0);
  const activeProjectSelection = useRef<string | null>(null);
  const retryLoadController = useRef<AbortController | null>(null);
  const routeRef = useRef(route);
  const pendingSaves = useRef(0);
  const failedProjects = useRef<string[]>([]);
  failedProjects.current = Object.keys(saveFailures);
  const noteSave = (projectId: string, failure?: SaveFailure) => setSaveFailures((current) => {
    if (!failure && !(projectId in current)) return current;
    const { [projectId]: _, ...others } = current;
    return failure ? { ...others, [projectId]: failure } : others;
  });
  const sourceConflict = conflictedProject === project.id;
  const saveFailure = saveFailures[project.id] ?? Object.values(saveFailures).find((failure) => failure.unanswered);
  const saveError = saveFailure?.text ?? storageError;
  const unsavedDraft = () => {
    const { id } = projectRef.current;
    const saved = serverSnapshots.current.get(id);
    return routeRef.current.screen === "editor" && sources.isLoaded(id) && saved !== undefined && saved !== JSON.stringify(projectRef.current);
  };
  const [saveAttempt, setSaveAttempt] = useState(0);
  workspaceRef.current = { projects, project, deployments, publishing };

  useEffect(() => {
    const generation = ++workspaceGeneration.current;
    return () => { if (workspaceGeneration.current === generation) workspaceGeneration.current++; };
  }, []);

  useEffect(() => {
    const saveWorkspaceOnPageExit = (event: Event) => {
      const current = workspaceRef.current;
      const mayStay = event.type === "beforeunload" && (pendingSaves.current > 0 || failedProjects.current.length > 0 || unsavedDraft() || hasSettingsDrafts());
      if (mayStay) event.preventDefault();
      try { persistWorkspace(projectsWithCurrentDraft(current), current.project.id, current.deployments, workspaceStorage); } catch {}
      if (!mayStay) sources.cancelAll();
    };
    window.addEventListener("pagehide", saveWorkspaceOnPageExit);
    window.addEventListener("beforeunload", saveWorkspaceOnPageExit);
    return () => {
      window.removeEventListener("pagehide", saveWorkspaceOnPageExit);
      window.removeEventListener("beforeunload", saveWorkspaceOnPageExit);
    };
  }, [workspaceStorage, sources]);

  const positions = useMemo(() => new Map<string, SourcePosition>(), [project.id]);
  const workshop = useRef<HTMLDivElement>(null);
  const [fileSearch, setFileSearch] = useState("");
  const editorRef = useRef<HTMLTextAreaElement>(null);
  const keyStore = useMemo(() => createAgentKeyStore(undefined, ownerSession.ownerId), [ownerSession.ownerId]);
  const durableKeyReady = Boolean(keyStore.getKey(agentSession.provider));
  const [explorerOpen, setExplorerOpen] = useState(false);
  const compact = useMediaQuery("(max-width: 900px), (pointer: coarse) and (max-width: 1199px) and (max-height: 500px)");
  const wide = useMediaQuery("(min-width: 1200px)");
  const [railOpen, setRailOpen] = useState(() => {
    try { return localStorage.getItem("konae:describe-rail") !== "closed"; } catch { return true; }
  });
  const rail = wide && !compact && railOpen;
  const railFolded = wide && !compact && !railOpen;
  const foldRail = (open: boolean) => {
    setRailOpen(open);
    try { localStorage.setItem("konae:describe-rail", open ? "open" : "closed"); } catch {}
    requestAnimationFrame(() => document.getElementById(open ? "describe-rail-fold" : "describe-rail-open")?.focus());
  };
  const [stage, setStage] = useState<PanelId>(() => placeFromHash(window.location.hash)?.panel ?? "preview");
  const [codeShare, setCodeShare] = useState(() => Number(localStorage.getItem("konae:code-share")) || 50);
  const [visited, setVisited] = useState<ReadonlySet<PanelId>>(() => new Set<PanelId>(["preview", "agent"]));
  const [toasts, setToasts] = useState<ToastItem[]>([]);
  const [exportAhead, setExportAhead] = useState(false);
  const toast = (message: string, tone: ToastItem["tone"] = "success") => {
    const id = Date.now() + Math.random();
    setToasts((current) => [...current, { id, tone, message }]);
    window.setTimeout(() => setToasts((current) => current.filter((item) => item.id !== id)), 7000);
  };

  useEffect(() => {
    try {
      const pending = sessionStorage.getItem("konae:local-history-attachment:v1");
      const dismissedThisPageLoad = (window as { konaeLocalAttachmentDismissed?: boolean }).konaeLocalAttachmentDismissed;
      if (pending && !dismissedThisPageLoad) setLocalAttachment(JSON.parse(pending));
    } catch { setOperationError("The local attachment handoff could not be read. Nothing was uploaded; return to /local and prepare it again."); }
  }, [ownerSession.ownerId]);

  useEffect(() => {
    setPlatformConfirmation(null);
    setExportAhead(false);
    return () => {
      resolvePlatformConfirmation.current?.(false);
      resolvePlatformConfirmation.current = null;
      settleAgentPublish({ status: "declined" });
    };
  }, [project.id]);

  const shownSection: PanelId = stage === "agent" && wide ? "preview" : stage;
  const displayedLayout = stageLayout(shownSection, { rail, codeShare });
  const updateLayout = (next: LayoutState) => {
    if (compact) {
      if (next.focused) setStage(next.focused);
      return;
    }
    if (next.root?.type === "split" && next.root.sizes[0] !== codeShare) {
      setCodeShare(next.root.sizes[0]);
      localStorage.setItem("konae:code-share", String(next.root.sizes[0]));
    }
  };
  const show = (panel: PanelId) => {
    if (panel === "explorer") return;
    setVisited((current) => current.has(panel) ? current : new Set(current).add(panel));
    if (panel === "agent" && wide) {
      if (!rail) foldRail(true);
      requestAnimationFrame(() => requestAnimationFrame(() => document.getElementById("agent-composer")?.focus()));
      return;
    }
    setStage(panel);
  };
  const visit = (panel: PanelId, section: SettingsSection = settingsSection) => {
    const hash = hashForPlace(panel, section);
    if (panel !== "explorer" && hash !== window.location.hash && !(panel === "agent" && wide)) {
      window.history.pushState({}, "", `${window.location.pathname}${window.location.search}${hash}`);
    }
    setSettingsSection(section);
    show(panel);
  };
  const [proposalPreview, setProposalPreview] = useState<ProposalPreview | null>(null);
  const [proposalPreparation, setProposalPreparation] = useState<{ proposal: AgentProposal; error?: string } | null>(null);
  const [previewFrame, setPreviewFrame] = useState<HTMLIFrameElement | null>(null);
  useEffect(() => {
    const preload = () => { for (const panel of [CapabilityWorkspace, WhatHappenedView, SettingsWorkspace]) panel.preload().catch(() => {}); };
    if (typeof window.requestIdleCallback === "function") {
      const id = window.requestIdleCallback(preload, { timeout: 3000 });
      return () => window.cancelIdleCallback(id);
    }
    const timer = window.setTimeout(preload, 1500);
    return () => window.clearTimeout(timer);
  }, []);
  const activeDeployment = deployments[project.id] ?? null;
  const sourceDigest = useSourceDigest(activeDeployment ? project : null);
  const createdDigest = activeDeployment ? null : readCreatedDigest(workspaceStorage, project.id);
  const currentDigest = useSourceDigest(createdDigest ? project : null);
  const asCreated = createdDigest !== null && (createdDigest === "pending" || currentDigest === null || currentDigest === createdDigest);
  useEffect(() => {
    if (createdDigest && createdDigest !== "pending" && (activeDeployment || (currentDigest !== null && currentDigest !== createdDigest))) forgetCreatedDigest(workspaceStorage, project.id);
  }, [createdDigest, currentDigest, activeDeployment, workspaceStorage, project.id]);
  const sameAsLive = sameAsDeployed(project, activeDeployment, sourceDigest);
  const undeployed = sameAsLive === false;
  const isFormTemplate = sameAsLive === true && formRules(project.files);
  const deployedDatabase = useMemo(() => activeDeployment ? new HostedDatabaseClient(activeDeployment.id) : undefined, [activeDeployment]);
  const databaseTarget = deployedDatabase ? databaseChoice ?? "deployed" : "local";
  const liveRows = useLiveRowCount(deployedDatabase, shownSection === "preview" || shownSection === "code");
  const actionContract = useActionContract(project.files["actions.json"], project.files["schema.sql"], project);
  const contractOpen = activeFile === ACTION_CONTRACT_MARKDOWN;
  const activeEncoded = !contractOpen && isEncoded(project, activeFile);
  const activeSource = contractOpen ? (actionContract.ok ? actionContract.markdown : actionContract.reason) : activeEncoded ? "" : project.files[activeFile] ?? "";
  const activeMeta = fileMetaFor(activeFile);
  const lines = activeSource.split("\n").length;

  useEffect(() => {
    setProjects((current) => {
      const index = current.findIndex((item) => item.id === project.id);
      if (index < 0) return current;
      if (current[index] === project) return current;
      return current.map((item) => item.id === project.id ? project : item);
    });
  }, [project]);

  useEffect(() => {
    const timeout = window.setTimeout(() => {
      try {
        persistWorkspace(projects, project.id, deployments, workspaceStorage);
      } catch (error) {
        setStorageError(errorText(error));
      }
    }, 350);
    return () => window.clearTimeout(timeout);
  }, [deployments, project, projects, workspaceStorage]);

  useEffect(() => {
    if (publishing) return;
    const timeout = window.setTimeout(() => {
      const current = workspaceRef.current;
      if (current.publishing) return;
      for (const item of projectsWithCurrentDraft(current)) {
        const draftHasSavedSources = sources.isLoaded(item.id) && Object.keys(item.files).length > 0;
        if (sources.hasSources(item.id) && !draftHasSavedSources) continue;
        const snapshot = JSON.stringify(item);
        if (synchronized.current.get(item.id) === snapshot) continue;
        synchronized.current.set(item.id, snapshot);
        pendingSaves.current++;
        setSaved(false);
        void sources.save(item).then(() => { serverSnapshots.current.set(item.id, snapshot); noteSave(item.id); }).catch((error) => {
          if (error instanceof SaveSupersededError) return;
          noteSave(item.id, { text: errorText(error), unanswered: isUnanswered(error) });
          if (isRevisionConflict(error) && projectRef.current.id === item.id) setConflictedProject(item.id);
        }).finally(() => {
          pendingSaves.current--;
          if (pendingSaves.current === 0) setSaved(true);
        });
      }
    }, 500);
    return () => window.clearTimeout(timeout);
  }, [projects, publishing, sources, saveAttempt]);

  const installPreviewFrame = (compiled: MiniAppProject) => {
    setPreviewProject(compiled);
    setPreviewEpoch((value) => value + 1);
  };
  const draftStillMatches = (snapshot: MiniAppProject) => JSON.stringify(projectRef.current) === JSON.stringify(snapshot);

  const installReloadedSources = (loaded: MiniAppProject, compiled: Awaited<ReturnType<typeof compilePreviewSnapshot>>) => {
    recordSavedSnapshot(loaded);
    noteSave(loaded.id);
    setProject(loaded);
    setProjects((current) => current.map((item) => item.id === loaded.id ? loaded : item));
    if (compiled) installPreviewFrame(compiled);
    setConflictedProject("");
    conflictedRevision.current = null;
  };

  const showReloadConflict = (projectId: string, revision: number, draftChanged = false) => {
    conflictedRevision.current = { projectId, revision };
    setConflictedProject(projectId);
    if (draftChanged) noteSave(projectId, { text: "This draft changed while saved sources were loading. Keep this draft or reload saved sources again.", unanswered: false });
  };

  type ReloadStep = "read" | "compile" | "verify";
  const reloadSavedSources = async (id: string, checks: {
    current: (step: ReloadStep) => boolean;
    onDraftChange: (revision: number, step: ReloadStep) => void;
    onRevisionChange?: () => void;
    cancelOnFailure?: boolean;
  }) => {
    let pending = false;
    try {
      const latest = await sources.reload(id);
      pending = true;
      const abort = (step: ReloadStep) => {
        sources.cancelReload(id);
        checks.onDraftChange(latest.revision, step);
      };
      if (!latest.project || !checks.current("read")) return abort("read");
      const compiled = await compilePreviewSnapshot(latest.project);
      if (!checks.current("compile")) return abort("compile");
      const currentRevision = await sources.inspectRevision(id);
      if (!checks.current("verify")) return abort("verify");
      if (currentRevision !== latest.revision) {
        sources.cancelReload(id);
        conflictedRevision.current = null;
        checks.onRevisionChange?.();
        return;
      }
      sources.acceptReload(id, latest);
      pending = false;
      installReloadedSources(latest.project, compiled);
    } catch (error) {
      if (pending || checks.cancelOnFailure) sources.cancelReload(id);
      throw error;
    }
  };

  useEffect(() => {
    if (route.screen !== "editor" || !sources.isLoaded(project.id)) return;
    let active = true;
    const check = async () => {
      const busy = () => pendingSaves.current > 0 || workspaceRef.current.publishing || sources.awaitsAnswer(project.id);
      if (document.hidden || busy()) return;
      try {
        const revision = await sources.inspectRevision(project.id);
        const known = conflictedRevision.current;
        if (!active || busy() || revision === sources.revision(project.id) || known?.projectId === project.id && known.revision === revision) return;
        const clean = JSON.stringify(projectRef.current) === serverSnapshots.current.get(project.id);
        if (!clean) {
          showReloadConflict(project.id, revision);
          return;
        }
        const baseline = JSON.stringify(projectRef.current);
        const selected = () => active && projectRef.current.id === project.id;
        await reloadSavedSources(project.id, {
          current: () => selected() && JSON.stringify(projectRef.current) === baseline,
          onDraftChange: (revision, step) => { if (selected()) showReloadConflict(project.id, revision, step === "verify"); },
        });
      } catch (error) {
        if (active && isSignedOutError(error)) refreshOwnerSession();
      }
    };
    const timer = window.setInterval(() => { void check(); }, 2500);
    const returned = () => { void check(); };
    document.addEventListener("visibilitychange", returned);
    void check();
    return () => { active = false; window.clearInterval(timer); document.removeEventListener("visibilitychange", returned); };
  }, [project.id, refreshOwnerSession, route.screen, sources]);

  const reloadConflictingSources = async () => {
    const id = project.id;
    const generation = workspaceGeneration.current;
    const baseline = JSON.stringify(projectRef.current);
    const selected = () => projectRef.current.id === id;
    const sameGeneration = () => generation === workspaceGeneration.current;
    try {
      await reloadSavedSources(id, {
        current: (step) => (step !== "verify" || sameGeneration()) && selected() && JSON.stringify(projectRef.current) === baseline,
        onDraftChange: (revision, step) => {
          if (step === "compile" || selected() && (step === "read" || sameGeneration())) showReloadConflict(id, revision, true);
        }, onRevisionChange: () => setConflictedProject(id), cancelOnFailure: true });
    } catch (error) {
      noteSave(id, { text: `Could not reload saved sources: ${errorText(error)}`, unanswered: false });
    }
  };

  const retrySave = () => {
    if (pendingSaves.current) return;
    for (const id of failedProjects.current) {
      if (id === conflictedProject) continue;
      sources.retry(id);
      synchronized.current.delete(id);
      noteSave(id);
    }
    setStorageError("");
    setSaveAttempt((value) => value + 1);
  };

  const awaitsKonae = Object.values(saveFailures).some((failure) => failure.unanswered);
  useEffect(() => {
    if (!awaitsKonae) return;
    window.addEventListener("online", retrySave);
    const timer = window.setInterval(retrySave, 10_000);
    return () => { window.removeEventListener("online", retrySave); window.clearInterval(timer); };
  }, [awaitsKonae, saveAttempt, conflictedProject]);

  useEffect(() => {
    const shortcut = (event: KeyboardEvent) => {
      const action = shortcutFor({
        key: event.key, metaKey: event.metaKey, ctrlKey: event.ctrlKey, inTextEntry: inTextEntry(event.target) });
      if (!action) return;
      event.preventDefault();
      if (action.kind === "run") {
        runPreview({ show: true });
        return;
      }
      if (action.kind === "toggle-explorer") {
        toggleExplorer({ focus: true });
        return;
      }
      const target = action.kind === "describe" ? (shownSection === "agent" ? "preview" : "agent") : action.panel;
      visit(target);
      if (!(target === "agent" && rail)) requestAnimationFrame(() => focusPanelTab(target));
    };
    window.addEventListener("keydown", shortcut);
    return () => window.removeEventListener("keydown", shortcut);
  });

  useEffect(() => {
    if (screen !== "editor") return;
    const timer = window.setTimeout(() => {
      void import("./components/WhatHappenedView");
      void import("./components/CapabilityWorkspace");
      void import("./components/SettingsWorkspace");
    }, 600);
    return () => window.clearTimeout(timer);
  }, [screen]);

  useEffect(() => {
    const viewport = window.visualViewport;
    const root = workshop.current;
    if (!compact || shownSection !== "code" || !viewport || !root) return;
    const fitKeyboard = () => {
      if (viewport.scale !== 1) return;
      root.style.setProperty("--code-height", viewport.height + "px");
      root.style.setProperty("--code-top", viewport.offsetTop + "px");
      root.toggleAttribute("data-short-code", viewport.height < 290);
      root.toggleAttribute("data-code-strip", viewport.height < 170);
    };
    fitKeyboard();
    viewport.addEventListener("resize", fitKeyboard);
    viewport.addEventListener("scroll", fitKeyboard);
    return () => {
      viewport.removeEventListener("resize", fitKeyboard);
      viewport.removeEventListener("scroll", fitKeyboard);
      root.style.removeProperty("--code-top");
      root.removeAttribute("data-code-strip");
      root.style.removeProperty("--code-height");
      root.removeAttribute("data-short-code");
    };
  }, [compact, shownSection, screen, project.id]);

  useEffect(() => {
    if (!compact || !explorerOpen || fileSearch || shownSection !== "code") return;
    workshop.current?.querySelector(".tree-file[aria-current]")?.scrollIntoView({ block: "nearest" });
  }, [compact, explorerOpen, fileSearch, shownSection, activeFile]);

  const closeExplorer = () => {
    setExplorerOpen(false);
    setFileSearch("");
    setTreeEdit(null);
  };

  const selectFile = (file: string) => {
    setActiveFile(file);
    setSelectedPath(file);
    if (compact) closeExplorer();
  };

  const updateFile = (value: string) => {
    if (contractOpen) return;
    setProject((current) => isEncoded(current, activeFile) ? current : {
...current, updatedAt: Date.now(), files: {...current.files, [activeFile]: value } });
  };

  const startNewEntry = (kind: "file" | "folder") => {
    const path = project.directories.includes(selectedPath) ? `${selectedPath}/` : "";
    setTreeEdit({ kind, path });
  };

  const startRename = () => {
    if (!selectedPath || protectedProjectPaths.has(selectedPath)) return;
    setTreeEdit({ kind: "rename", path: selectedPath });
  };

  const submitTreeEdit = () => {
    if (!treeEdit) return;
    const { kind, path } = treeEdit;
    if (kind !== "rename" && !path.trim()) {
      setTreeEdit({ ...treeEdit, error: kind === "file" ? "Enter a file path, for example src/tasks.js." : "Enter a folder path, for example src/features." });
      return;
    }
    try {
      const current = projectRef.current;
      const tree = { files: current.files, directories: current.directories, encodings: current.encodings };
      const next = kind === "rename" ? renamePath(tree, selectedPath, path)
        : kind === "file" ? createFile(tree, path, normalizeProjectPath(path) === "actions.json" ? emptyActionSource : "") : createDirectory(tree, path);
      const destination = normalizeProjectPath(path) ?? (kind === "rename" ? selectedPath : "");
      setProject({ ...current, ...next, updatedAt: Date.now() });
      if (kind === "file") selectFile(destination);
      if (kind === "rename") {
        for (const [file, position] of [...positions]) {
          if (!pathContains(selectedPath, file)) continue;
          positions.delete(file);
          positions.set(renamedPath(file, selectedPath, destination), position);
        }
        setActiveFile((file) => renamedPath(file, selectedPath, destination));
      }
      setSelectedPath(destination);
      setTreeEdit(null);
    } catch (error) {
      setTreeEdit({ ...treeEdit, error: errorText(error) });
    }
  };

  const deletePath = (path: string) => {
    if (!path || protectedProjectPaths.has(path)) return;
    const current = projectRef.current;
    setProject({
      ...current,
      ...removePath({ files: current.files, directories: current.directories, encodings: current.encodings }, path),
      updatedAt: Date.now() });
    for (const file of positions.keys()) if (pathContains(path, file)) positions.delete(file);
    if (pathContains(path, activeFile)) setActiveFile("app.js");
    setSelectedPath("app.js");
    setPendingDelete(null);
  };

  const compilePreviewSnapshot = async (snapshot: MiniAppProject): Promise<MiniAppProject | null> => {
    const version = ++previewBuildVersion.current;
    setPreviewFailure(null);
    try {
      const compiled = await buildPreviewProject(snapshot);
      return version === previewBuildVersion.current ? compiled : null;
    } catch (error) {
      if (version === previewBuildVersion.current) {
        setPreviewFailure({ projectId: snapshot.id, reason: previewBuildReason(error), detail: errorText(error) });
      }
      return null;
    }
  };

  const isCurrentProjectSelection = (projectId: string, version: number) =>
    version === projectSelectionVersion.current
    && routeRef.current.screen === "editor" && routeRef.current.projectId === projectId;

  const invalidateProjectSelection = () => {
    projectSelectionVersion.current++;
    previewBuildVersion.current++;
    activeProjectSelection.current = null;
    retryLoadController.current?.abort();
    retryLoadController.current = null;
  };

  const resetProjectControls = (file: EditorFile) => {
    setThreadResetToken((token) => token + 1);
    closeExplorer();
    selectFile(file);
    setDatabaseTarget(null);
  };

  const acceptProjectSelection = (loadedProject: MiniAppProject, selectionVersion: number, fromSourceLoad = false) => {
    if (!isCurrentProjectSelection(loadedProject.id, selectionVersion)) return;
    activeProjectSelection.current = loadedProject.id;
    if (fromSourceLoad) {
      setProjects((current) => current.map((item) => item.id === loadedProject.id ? loadedProject : item));
      recordSavedSnapshot(loadedProject);
    }
    setProject(loadedProject);
    setOperationError("");
    void compilePreviewSnapshot(loadedProject).then((compiled) => {
      if (compiled && activeProjectSelection.current === loadedProject.id
        && isCurrentProjectSelection(loadedProject.id, selectionVersion)
        && projectRef.current.id === loadedProject.id
        && draftStillMatches(loadedProject)) installPreviewFrame(compiled);
    });
    resetProjectControls("app.js");
    setLoadingProjectId("");
    setProjectLoadError("");
  };

  const loadProjectSelection = async (id: string, version: number, signal: AbortSignal) => {
    const current = () => !signal.aborted && isCurrentProjectSelection(id, version);
    try {
      const loadedProject = await sources.loadProject(id, signal);
      if (!current()) return;
      if (loadedProject) acceptProjectSelection(loadedProject, version, true);
      else setProjectLoadError("This project no longer has saved sources.");
    } catch (error) {
      if (current()) setProjectLoadError(errorText(error));
    }
  };

  const runPreview = ({ show: reveal = false }: { show?: boolean } = {}) => {
    const snapshot = project;
    if (reveal && compact) visit("preview");
    void compilePreviewSnapshot(snapshot)
      .then((compiled) => {
        if (!compiled || !draftStillMatches(snapshot)) return;
        installPreviewFrame(compiled);
        if (reveal && !compact && shownSection !== "code") visit("preview");
      });
  };

  useEffect(() => {
    if (sources.hasSources(project.id)) return;
    let cancelled = false;
    const snapshot = project;
    void compilePreviewSnapshot(snapshot).then((compiled) => {
      if (!cancelled && compiled && projectRef.current.id === snapshot.id && draftStillMatches(snapshot)) setPreviewProject(compiled);
    });
    return () => { cancelled = true; previewBuildVersion.current++; };
  }, [project.id, sources]);

  projectRef.current = project;
  routeRef.current = route;

  useEffect(() => {
    if (route.screen === "editor" && projects.some((item) => item.id === route.projectId)) document.title = `${project.name} · Konae`;
  }, [route, project.name, projects]);

  useEffect(() => {
    const timer = window.setTimeout(() => {
      void import("./components/CapabilityWorkspace");
      void import("./components/WhatHappenedView");
      void import("./components/SettingsWorkspace");
    }, 800);
    return () => window.clearTimeout(timer);
  }, []);

  const managedBuild = useProjectBuilds({
    ownerId: ownerSession.ownerId,
    projectId: project.id,
    draft: project,
    project: () => projectRef.current,
    deploymentId: () => deploymentsRef.current[project.id]?.id,
    sources,
    active: screen === "editor" && route.projectId === project.id && sources.isLoaded(project.id) && !loadingProjectId,
    onSaved(before, next) {
      recordSavedSnapshot(next);
      if (projectRef.current !== before) return;
      projectRef.current = next;
      setProject(next);
      agentRef.current?.reseed(next.files, next.encodings);
      toast("Dependency changes saved.");
    } });

  const durableRecoveryStaging = (import.meta.env.DEV || import.meta.env.VITE_KONAE_DURABLE_STAGING === "true")
    && new URLSearchParams(window.location.search).get("agent") === "durable-recovery";

  const ensureAgent = () => {
    if (agentRef.current) return Promise.resolve<KonaeAgentHandle | null>(agentRef.current);
    if (!agentLoad.current) {
      const agentMode = new URLSearchParams(window.location.search).get("agent");
      const stagingDurable = (import.meta.env.DEV || import.meta.env.VITE_KONAE_DURABLE_STAGING === "true") && agentMode === "durable-local";
      const stagingRecovery = durableRecoveryStaging;
      let selectedProject = projectRef.current;
      const projectId = selectedProject.id;
      const generation = workspaceGeneration.current;
      const initialization: Promise<KonaeAgentHandle | null> = import("./agent/harness")
        .then(async ({ createKonaeAgent, createDurableKonaeAgent }) => {
          const selectedConfig = agentSession;
          let leaseLost = false;
          let activeLeaseCheck: (() => Promise<void>) | null = null;
          const current = () => agentLoad.current === initialization && projectRef.current.id === projectId
            && workspaceGeneration.current === generation && !leaseLost;
          if (!current()) return null;
          let durableRecoveryOptions: Record<string, unknown> = {};
          let activeGeneration: number | null = null;
          let activeExecutorId: string | null = null;
          let activeConversationId: string | null = null;
          let recoveredFiles: Record<string, string> | undefined;
          let recoveredBinaryFiles: Record<string, string> | undefined;
          let recoveredEncodings: Record<string, "base64"> | undefined;
          const restoreSeed = stagedRestoreSeedRef.current;
          let dispositionAfterInitialize: import("./agent/durable-checkpoints").CheckpointStatus | null = null;
          let recoveredSavedReadback: { revision: number; project: MiniAppProject } | undefined;
          let lateApplyCandidate: import("./agent/durable-checkpoints").CheckpointRead | null = null;
          if (stagingRecovery) {
            const [{ createDurableConversation, readDurableConversation, readLatestDurableCheckpoint, listDurableConversations, readDurableLease, openDurableStorage, readDurableBlob }, { openDurableHistory }, { createCheckpointDraft, recoverCheckpoint, reconcileInterruptedApply }, { ToolResultEntry }] = await Promise.all([
              import("./agent/durable-storage"), import("./agent/durable-engine"), import("./agent/durable-checkpoints"), import("@earendil-works/pi-durable"),
            ]);
            const key = `konae:durable-recovery:${ownerSession.ownerId}:${projectId}`;
            const executorKey = `konae:durable-executor:${ownerSession.ownerId}:${projectId}`;
            const executorId = localStorage.getItem(executorKey) ?? crypto.randomUUID();
            localStorage.setItem(executorKey, executorId);
            activeExecutorId = executorId;
            const params = new URLSearchParams(window.location.search);
            let conversationId = params.get("conversation") ?? localStorage.getItem(key) ?? "";
            let info = conversationId ? await readDurableConversation(projectId, conversationId, ownerSession.ownerId).catch(() => null) : null;
            let parentCheckpointId: string | undefined = stagedParentCheckpointRef.current ?? undefined;
            let parentConversationId: string | undefined = stagedParentConversationRef.current ?? undefined;
            let restoreProvenance = restoreSeed?.provenance;
            let requiresLinkedAttempt = false;
            let checkpointStatus: import("./agent/durable-checkpoints").CheckpointStatus = "working";
            let historicalGate: import("./agent/contracts").ValidationResult | undefined;
            let candidateId: string | undefined;
            const observedAtOpen = await sources.observeSaved(projectId);
            if (!current()) return null;
            if (!observedAtOpen.project) throw new Error("Saved sources could not be read for proposal recovery.");
            const { revision: savedRevision, project: savedProject } = observedAtOpen;
            const restoreSeedAtOpen = stagedRestoreSeedRef.current;
            if (restoreSeedAtOpen && restoreSeedAtOpen.sourceRevision !== savedRevision) throw new Error("Saved sources changed while restoring this checkpoint. Its candidate remains in the parent history; restore again against the current source base.");
            recoveredSavedReadback = { revision: savedRevision, project: savedProject };
            sources.markPublished(projectId, savedRevision, savedProject);
            setProject(savedProject);
            projectRef.current = savedProject;
            selectedProject = savedProject;
            const snapshot = ({ files, encodings }: SourceFiles): SourceFiles => ({ files: { ...files }, encodings });
            let base = snapshot(savedProject);
            let committedScratch = base;
            let pendingScratch = committedScratch;
            const resetScratch = (files: SourceFiles) => {
              committedScratch = snapshot(files);
              pendingScratch = committedScratch;
            };
            const restoreScratch = (candidate: SourceFiles) => {
              recoveredEncodings = candidate.encodings ?? {};
              recoveredFiles = textFiles({ files: candidate.files, encodings: recoveredEncodings });
              recoveredBinaryFiles = Object.fromEntries(Object.entries(candidate.files).filter(([path]) => isEncoded(candidate, path)));
              resetScratch(candidate);
            };
            const resetBase = (source: SourceFiles) => {
              base = snapshot(source);
              resetScratch(base);
            };
            let inspectedNativeSnapshot: import("./agent/durable-storage").NativeBatchSnapshot | undefined;
            const readNativePrefix = async (id: string, throughSequence: number) => {
              const history = await openDurableHistory(projectId, id, ownerSession.ownerId);
              try {
                if (history.info.lastSeq !== throughSequence) throw new Error("The native conversation advanced beyond this checkpoint.");
                if (!history.conversation) throw new Error("The native conversation context is unavailable.");
                inspectedNativeSnapshot = history.nativeSnapshot;
                const contextView = await history.conversation.context(BACKGROUND_CONTEXT);
                return { ...contextView, sequence: throughSequence };
              } finally { await history.close(); }
            };
            if (info) {
              const latest = await readLatestDurableCheckpoint({ projectId, conversationId, ownerId: ownerSession.ownerId });
              if (latest) {
                if ((latest.payload as any)?.lifecycle?.origin === "local-attachment" && (latest.payload as any)?.lifecycle?.inspectionOnly === true) {
                  throw new Error("This local attachment is preserved for reading only: its native pending work or pre-attachment tool details were not preserved, so it cannot be continued. The attached files remain an inspection-only proposal checkpoint.");
                }
                const recovered = await recoverCheckpoint(latest, (digest) => readDurableBlob({ projectId, conversationId, ownerId: ownerSession.ownerId }, digest), { revision: savedRevision, files: base }, (sequence) => readNativePrefix(conversationId, sequence));
                parentConversationId = recovered.parentConversationId ?? parentConversationId;
                parentCheckpointId = recovered.parentCheckpointId ?? parentCheckpointId;
                restoreProvenance = recovered.restoreProvenance ?? restoreProvenance;
                if (restoreProvenance) {
                  stagedParentConversationRef.current = restoreProvenance.parentConversationId;
                  stagedParentCheckpointRef.current = restoreProvenance.parentCheckpointId;
                  if (recovered.readable) setRestoredProposalReview({
                    sourceRevision: recovered.sourcesRevision,
                    files: stagedCheckpointDiff(recovered.base, recovered.scratch),
                    provenance: restoreProvenance });
                }
                historicalGate = recovered.historicalGate as import("./agent/contracts").ValidationResult | undefined;
                candidateId = recovered.candidateId;
                const interruptedApply = recovered.status === "applied-unsaved" || recovered.status === "apply-unknown";
                const interruptedConflict = "The interrupted Apply conflicts with current saved sources. This immutable candidate remains inspectable; start a linked attempt from current saved sources without merging it.";
                let staleReason: string | undefined;
                if (!recovered.readable || latest.sequence !== info.lastSeq) {
                  staleReason = recovered.error ?? "Saved sources or conversation history advanced. This immutable candidate remains inspectable; start a linked attempt from current saved sources without merging it.";
                } else {
                  const reconcileApply = () => reconcileInterruptedApply(recovered, { revision: savedRevision, files: savedProject });
                  if (interruptedApply) lateApplyCandidate = recovered;
                  if (recovered.stale) {
                    if (!interruptedApply) {
                      staleReason = "Saved sources advanced. This immutable candidate remains inspectable; start a linked attempt from current saved sources without merging it.";
                    } else if (await reconcileApply() === "saved") {
                      dispositionAfterInitialize = "saved";
                      checkpointStatus = dispositionAfterInitialize;
                      durableSourceRevisionRef.current = savedRevision;
                      resetBase(savedProject);
                    } else staleReason = interruptedConflict;
                  } else {
                    if (["working", "proposal", "applied-unsaved", "apply-unknown"].includes(recovered.status)) {
                      restoreScratch(recovered.scratch);
                      checkpointStatus = recovered.status;
                      durableSourceRevisionRef.current = recovered.sourcesRevision;
                    }
                    if (recovered.status === "proposal" || interruptedApply || JSON.stringify(recovered.scratch.files) !== JSON.stringify(textFiles(savedProject))) {
                      recoveredProposalRef.current = true;
                      setOperationError(RECOVERED_PREVIEW_RESET_NOTICE);
                    }
                    if (interruptedApply) {
                      if (await reconcileApply() === "unchanged") {
                        dispositionAfterInitialize = "proposal";
                        checkpointStatus = dispositionAfterInitialize;
                      } else staleReason = interruptedConflict;
                    }
                  }
                }
                if (staleReason !== undefined) {
                  parentCheckpointId = latest.checkpointId;
                  setStaleRecoveryReview({ checkpointId: latest.checkpointId, reason: staleReason, files: stagedCheckpointDiff(recovered.base, recovered.scratch) });
                  setOperationError(staleReason);
                  setDurableApplyBlocked(true);
                  requiresLinkedAttempt = true;
                  conversationId = "";
                  info = null;
                }
              } else if (info.lastSeq === 0) {
                parentCheckpointId = stagedParentCheckpointRef.current ?? undefined;
                parentConversationId = stagedParentConversationRef.current ?? undefined;
                if (restoreSeed) restoreScratch({ files: restoreSeed.candidate, encodings: restoreSeed.encodings });
                durableSourceRevisionRef.current = savedRevision;
                checkpointStatus = "working";
              } else {
                setOperationError("This conversation has no readable checkpoint. Its history is preserved and a new attempt starts from current saved sources.");
                setStaleRecoveryReview({ checkpointId: stagedParentCheckpointRef.current ?? "", reason: "This conversation has no readable checkpoint. Its history is preserved; start a linked attempt from current saved sources.", files: [] });
                conversationId = "";
                info = null;
                requiresLinkedAttempt = true;
              }
            }
            if (requiresLinkedAttempt) return null;
            if (!info) {
              const { items: [previousConversation] } = await listDurableConversations(projectId, ownerSession.ownerId);
              if (previousConversation) {
                const lease = await readDurableLease(projectId, previousConversation.id, ownerSession.ownerId);
                if (lease.live) throw new Error("Another device still holds this project's live execution lease. Ask it to stop and release before continuing.");
                if (lease.unresolvedEffects) throw new Error("An admitted or ambiguous write needs read-back and reconciliation before this project can continue.");
              }
              if (!current()) return null;
              const created = await createDurableConversation(projectId, ownerSession.ownerId);
              if (!current()) return null;
              conversationId = created.id;
              info = created;
              inspectedNativeSnapshot = undefined;
              recoveredFiles = undefined;
              recoveredProposalRef.current = false;
              setStaleRecoveryReview(null);
              setDurableApplyBlocked(false);
              durableSourceRevisionRef.current = savedRevision;
              resetBase(observedAtOpen.project);
              checkpointStatus = "working";
              if (parentCheckpointId) showRecoveryConversation(conversationId);
            }
            localStorage.setItem(key, conversationId);
            activeConversationId = conversationId;
            durableRecoveryRef.current = true;
            let acknowledgedSequence = info?.lastSeq ?? 0;
            const openStorage = async () => {
              const currentInfo = await readDurableConversation(projectId, conversationId, ownerSession.ownerId);
              const expectedSequence = acknowledgedSequence;
              if (currentInfo.lastSeq !== expectedSequence) throw new Error("Conversation history advanced beyond the inspected checkpoint. Reload recovery before continuing.");
              const durableStorage = await import("./agent/durable-storage");
              let lease = await durableStorage.readDurableLease(projectId, conversationId, ownerSession.ownerId);
              if (lease.live) throw new Error("Another device still holds this project's live execution lease. Ask it to stop and release before continuing.");
              if (lease.unresolvedEffects) {
                const effects = await durableStorage.readDurableEffects(projectId, conversationId, ownerSession.ownerId);
                for (const effect of effects) {
                  if (effect.state !== "unknown" || (effect.tool !== "project_build" && effect.tool !== "project_build_cancel")) continue;
                  const { run, baseRevision } = await observeBuildEffect(projectId, conversationId, effect);
                  managedBuild.recoverBuild(run, baseRevision);
                }
                lease = await durableStorage.readDurableLease(projectId, conversationId, ownerSession.ownerId);
              }
              if (lease.unresolvedEffects) {
                const pending = (await durableStorage.readDurableEffects(projectId, conversationId, ownerSession.ownerId)).find((effect) => effect.state === "unknown" && effect.tool === "project_sources_save");
                if (!pending || !lateApplyCandidate) throw new Error("An admitted or ambiguous write needs its documented read-back and reconciliation before this project can continue.");
                const observed = await sources.observeSaved(projectId, observeAgentCall({ ...pending, projectId, conversationId }));
                if (!observed.project) throw new Error("The authorized source read-back did not return the saved project. Its outcome remains unknown; no save was replayed.");
                const { reconcileInterruptedApply } = await import("./agent/durable-checkpoints");
                const applyOutcome = await reconcileInterruptedApply(lateApplyCandidate, { revision: observed.revision, files: observed.project });
                if (applyOutcome === "conflict" || applyOutcome === "unknown") throw new Error("The authorized source read-back found a changed or incomplete source state. The candidate remains preserved; no save was replayed.");
                checkpointStatus = applyOutcome === "saved" ? "saved" : "proposal";
                dispositionAfterInitialize = checkpointStatus;
                durableSourceRevisionRef.current = observed.revision;
                recoveredSavedReadback = { revision: observed.revision, project: observed.project };
                resetBase(observed.project);
                lease = await durableStorage.readDurableLease(projectId, conversationId, ownerSession.ownerId);
              }
              if (lease.unresolvedEffects) throw new Error("An admitted or ambiguous write needs read-back and reconciliation before this project can continue.");
              const storage = await openDurableStorage({
                projectId, conversationId, ownerId: ownerSession.ownerId, executorId,
                nativeSnapshot: inspectedNativeSnapshot, onLeaseLost: (error) => { leaseLost = true;
                  setOperationError(`Shared execution is stopping. ${errorText(error)}`);
                  agentRef.current?.interrupt();
                },
                onAcknowledged(sequence) { acknowledgedSequence = sequence; },
                checkpoint: async (writes, sequence) => {
                  const currentRevision = await sources.inspectRevision(projectId);
                  if (currentRevision !== (durableSourceRevisionRef.current ?? savedRevision)) throw new Error("Saved sources changed during this conversation. Start a linked attempt from the current revision before continuing.");
                  if (writes.some((write: any) => write.type === "entry" && write.value?.kind === ToolResultEntry.kind)) {
                    committedScratch = pendingScratch;
                  }
                  const input = await createCheckpointDraft({
                    projectId, sourcesRevision: durableSourceRevisionRef.current ?? savedRevision,
                    base, scratch: committedScratch,
                    modelView: committedScratch, modelContext: { sequence }, nativeSequence: sequence,
                    validationSettings: { modules: selectedProject.modules ?? {} },
                    historicalGate, ...(candidateId ? { candidateId } : {}),
                    status: checkpointStatus, ...(parentCheckpointId ? { parentCheckpointId } : {}),
...(parentConversationId ? { parentConversationId } : {}),...(restoreProvenance ? { restoreProvenance } : {}) });
                  return input;
                } });
              const replayedSequence = (storage as any).hydratedSequence as number;
              const nativeSequence = await (storage as any).lastSequence();
              if (replayedSequence !== expectedSequence || nativeSequence !== expectedSequence) throw new Error("Conversation history changed while opening its checkpoint. Reload recovery before continuing.");
              activeGeneration = await (storage as any).claimWriter(lease.generation, executorId, true);
              activeLeaseCheck = () => (storage as any).assertLease();
              return storage;
            };
            durableRecoveryOptions = {
              ownerId: ownerSession.ownerId, conversationId, sourceRevision: savedRevision, recoveredFiles, recoveredBinaryFiles, recoveredEncodings,
              ...(restoreSeed ? { restoredModelContext: { messages: restoreSeed.messages }, restoreProvenance: restoreSeed.provenance } : {}),
              openStorage,
              assertExecution: async () => {
                if (!current() || activeGeneration === null || !activeLeaseCheck) throw new Error("Shared execution has stopped. Continue again from the current saved conversation.");
                await activeLeaseCheck();
              },
              executionIdentity: () => activeGeneration !== null && activeExecutorId && activeConversationId
                ? { projectId, conversationId: activeConversationId, executorId: activeExecutorId, generation: activeGeneration }
                : null,
              onMutation(files: Record<string, string>, encodings?: MiniAppProject["encodings"]) {
                pendingScratch = snapshot({ files, encodings });
              }, onValidation(result: import("./agent/contracts").ValidationResult) { historicalGate = result;
                checkpointStatus = result.ok ? "proposal" : "working";
                if (result.ok) candidateId ??= crypto.randomUUID();
              },
              onCheckpointStatus(status: import("./agent/durable-checkpoints").CheckpointStatus, files: Record<string, string>, saved?: { revision: number; project: MiniAppProject }, encodings?: MiniAppProject["encodings"]) {
                checkpointStatus = status;
                if (status === "saved" && saved) {
                  durableSourceRevisionRef.current = saved.revision;
                  resetBase(saved.project);
                } else {
                  resetScratch({ files, encodings });
                }
              },
              onSavedSourceReadback(revision: number, saved: MiniAppProject) {
                durableSourceRevisionRef.current = revision;
                base = snapshot(saved);
                committedScratch = pendingScratch;
              } };
          }
          const freezeScratch = (candidate: MiniAppProject) => freezeEditorCandidate(candidate, {
            ownerId: ownerSession.ownerId,
            baseRevision: sources.revision(candidate.id) ?? 0,
            deploymentId: deploymentsRef.current[candidate.id]?.id });
          const commonOptions: Omit<KonaeAgentOptions, "platform" | "releaseFacts"> & { isCurrent: () => boolean } = {
            isCurrent: current,
            liveDatabase: () => hostLifecycleRef.current!.lifecycle.appliedHost.exportDatabase(),
            sourceFiles: () => projectRef.current,
            managedBuild: async (request, signal, callId) => {
              if (!current()) throw new Error("Open this project's conversation before building its candidate.");
              if (!stagingRecovery) return managedBuild.agentBuild(projectRef.current, platformMcp, request, signal);
              if (!callId || activeGeneration === null || !activeExecutorId || !activeConversationId) {
                throw new Error("Shared build execution is unavailable. Continue the conversation to reclaim its lease.");
              }
              const client = buildAgentClient({ projectId, conversationId: activeConversationId, executorId: activeExecutorId, generation: activeGeneration, callId }, async () => {
                if (!current() || !activeLeaseCheck) throw new Error("Shared build execution has stopped.");
                await activeLeaseCheck();
              });
              return managedBuild.agentBuild(projectRef.current, client, request, signal, durableSourceRevisionRef.current ?? undefined);
            },
            functionPreparation: async (files, encodings) => {
              const candidate = materializeScratchProject(projectRef.current, { files, encodings });
              const { buildProjectInBrowser } = await import("./runtime/browser-build");
              const built = await buildProjectInBrowser(candidate);
              if (!built.serverArtifact) return { status: "accepted" as const, scratchRevision: "no-functions", buildFingerprint: "no-functions" };
              const scratch = await freezeScratch(candidate);
              return checkFunctionCandidate((name, args, signal) => platformMcp.call(name, args, signal), candidate.id, scratch.candidateDigest, built.serverArtifact);
            },
            previewTest: async (files, test, signal, encodings) => {
              const { runPreviewTest } = await import("./agent/preview-test");
              const candidate = materializeScratchProject(projectRef.current, { files, encodings });
              const frozen = await freezeScratch(candidate);
              const report = await runPreviewTest(frozen.project, hostLifecycleRef.current!.lifecycle.appliedHost, test, signal);
              return { ...report, revision: frozen.candidateDigest };
            } };
          const options: KonaeAgentOptions = {
...commonOptions, releaseFacts: async () => { const current = projectRef.current;
              const deploymentId = deploymentsRef.current[current.id]?.id;
              const facts = await readReleaseFacts(current.id, deploymentId);
              const modules = deploymentId ? await readModuleStates(deploymentId) : current.modules;
              return { ...facts, visibility: current.manifest.visibility === "private" ? "private" : "public", modules };
            },
            platform: {
              reviewQuery,
              queryTestRows: (sql) => hostLifecycleRef.current!.lifecycle.appliedHost.queryTestRows(sql),
              listTools: (signal) => platformMcp.listTools(signal),
              call: (name, args, signal) => platformMcp.call(name, args, signal),
              ...(stagingRecovery ? { callAgent: (name: string, args: Record<string, unknown>, callId: string, signal?: AbortSignal, observesCallId?: string) => {
                if (!current() || activeGeneration === null || !activeExecutorId) throw new Error("Shared execution is not active. Choose Continue from the current project's saved conversation.");
                if (!activeConversationId) throw new Error("Shared conversation identity is unavailable.");
                return platformMcp.callForAgent(name, args, { projectId, conversationId: activeConversationId, executorId: activeExecutorId, generation: activeGeneration, callId, ...(observesCallId ? { observesCallId } : {}) }, signal);
              } } : {}),
              deploymentForProject: (projectId) => deploymentsRef.current[projectId]?.id ?? null,
              confirm: (request) => new Promise<boolean>((resolve) => {
                if (request.projectId !== projectRef.current.id) { resolve(false); return; }
                resolvePlatformConfirmation.current?.(false);
                resolvePlatformConfirmation.current = resolve;
                setDeployOpen(false);
                setSettingsOpen(false);
                setPlatformConfirmation(request);
              }),
              publish: async (projectId, callId) => {
                if (projectId !== projectRef.current.id) return { status: "declined" };
                const pending = pendingPublications.current.get(projectId);
                if (pending) return { status: "failed", error: pending.message };
                const execution = activeGeneration !== null && activeExecutorId && activeConversationId
                  ? { projectId, conversationId: activeConversationId, executorId: activeExecutorId, generation: activeGeneration, callId: `${callId ?? crypto.randomUUID()}-permissions` }
                  : null;
                if (stagingRecovery && !execution) return { status: "failed", error: "Shared execution is not active. Continue from the current saved conversation." };
                try {
                  const inspect = execution
                    ? await platformMcp.callForAgent<{ can?: Record<string, unknown> }>("session_inspect", {}, execution)
                    : await platformMcp.call<{ can?: Record<string, unknown> }>("session_inspect");
                  if (inspect.can?.publish !== true) return { status: "failed", error: "session_inspect.can.publish is no longer granted. The Deploy dialog was not opened." };
                } catch (error) { return { status: "failed", error: errorText(error) }; }
                if (!current()) return { status: "declined" };
                return new Promise<PublishOutcome>((resolve) => {
                  settleAgentPublish({ status: "declined" });
                  agentPublishRequest.current = { callId: callId ?? crypto.randomUUID(), shared: stagingRecovery, resolve };
                  settlePlatformConfirmation(false);
                  showDeployDialog();
                });
              }, onChanged: () => setDomainVersion((version) => version + 1) } };
          const handle = stagingRecovery
            ? createDurableKonaeAgent(selectedProject, selectedConfig, keyStore, { ...options, ...durableRecoveryOptions, isCurrent: current })
            : stagingDurable
            ? createDurableKonaeAgent(selectedProject, selectedConfig, keyStore, commonOptions)
            : createKonaeAgent(selectedProject, selectedConfig, keyStore, options);
          if (stagingRecovery) await handle.initialize?.();
          if (!current()) { handle.dispose(); return null; }
          if (stagingRecovery && dispositionAfterInitialize && recoveredSavedReadback) await handle.recordDisposition?.(dispositionAfterInitialize, recoveredFiles ?? textFiles(projectRef.current), recoveredSavedReadback);
          if (!current()) { handle.dispose(); return null; }
          agentRef.current = handle;
          setAgent(handle);
          if (restoreSeed) {
            stagedRestoreSeedRef.current = null;
            stagedParentConversationRef.current = null;
            stagedParentCheckpointRef.current = null;
          }
          return handle;
        })
        .catch((error) => {
          if (stagingRecovery && agentLoad.current === initialization) setOperationError(errorText(error));
          return null;
        });
      agentLoad.current = initialization;
      void initialization.then((handle) => {
        if (!handle && agentLoad.current === initialization) agentLoad.current = null;
      });
    }
    return agentLoad.current;
  };

  useEffect(() => {
    if (!pendingDurableContinue || !durableRecoveryStaging) return;
    let active = true;
    void ensureAgent().then((handle) => {
      if (!active) return;
      if (!handle) setOperationError("Continue could not be started. The saved conversation remains readable.");
      else { setDurableHistoryOpen(false); setOperationError(RECOVERED_PREVIEW_RESET_NOTICE); }
    }).finally(() => { if (active) setPendingDurableContinue(""); });
    return () => { active = false; };
  }, [pendingDurableContinue, durableRecoveryStaging]);

  const showRecoveryConversation = (conversationId: string, agentMode?: "durable-recovery") => {
    const url = new URL(window.location.href);
    if (agentMode) url.searchParams.set("agent", agentMode);
    url.searchParams.set("conversation", conversationId);
    history.replaceState(null, "", url);
  };

  const resetRecoveryAgent = () => {
    agentRef.current?.dispose();
    agentRef.current = null;
    agentLoad.current = null;
    setAgent(null);
    setThreadResetToken((token) => token + 1);
  };

  const beginDurableContinue = (conversationId: string) => {
    if (!durableRecoveryStaging) return;
    if (!durableKeyReady) {
      setOperationError("Add a provider key saved in this browser before continuing. Reading shared history does not need a key.");
      setSettingsOpen(true);
      return;
    }
    void platformMcp.call<{ can?: Record<string, unknown> }>("session_inspect", {}).then((session) => {
      if (session.can?.read !== true) throw new Error("Current session_inspect.can.read permission is not granted. History remains readable; continuation did not start.");
      showRecoveryConversation(conversationId, "durable-recovery");
      const executorKey = `konae:durable-executor:${ownerSession.ownerId}:${project.id}`;
      if (!localStorage.getItem(executorKey)) localStorage.setItem(executorKey, crypto.randomUUID());
      resetRecoveryAgent();
      setOperationError("");
      setDurableApplyBlocked(false);
      setPendingDurableContinue(conversationId);
    }).catch((error) => setOperationError(errorText(error)));
  };

  const recoveryReadTool = async (effect: DurableEffectReceipt) => {
    const guide = await platformMcp.call<{ readBack?: { map?: Record<string, unknown> } }>("platform_guide", { topic: "rules" });
    const documented = guide.readBack?.map?.[effect.tool];
    return documented === "release_read" && !effect.intent?.planId ? "project_inspect" : documented;
  };

  const effectReadIsCurrent = (isCurrent: () => boolean) =>
    isCurrent() && projectRef.current.id === project.id && ownerSessionRef.current.ownerId === ownerSession.ownerId;

  const checkEffectPermissions = (current: () => boolean, refusal: string, session: { can?: Record<string, unknown> }) => {
    if (!current()) throw new Error(`The selected owner, project or conversation changed. ${refusal}`);
    if (session.can?.read !== true) throw new Error(`Current session_inspect.can.read permission is not granted. ${refusal}`);
    return session.can;
  };

  const prepareDurableEffectRead = async (conversationId: string, effect: DurableEffectReceipt, sql: string | undefined, isCurrent: () => boolean) => {
    const current = () => effectReadIsCurrent(isCurrent);
    if (!current()) throw new Error("The selected owner, project or conversation changed. Choose the effect again before reading it.");
    if (effect.state !== "unknown") throw new Error("The effect is still running or has already been resolved. Refresh history before continuing.");
    const session = await platformMcp.call<{ can?: Record<string, unknown> }>("session_inspect", {});
    const permissions = checkEffectPermissions(current, "No read-back was sent.", session);
    const expectedRead = await recoveryReadTool(effect);
    if (!current()) throw new Error("The selected owner, project or conversation changed. No read-back was sent.");
    if (typeof expectedRead !== "string") throw new Error("platform_guide rules does not document a read-back for this effect. Its outcome remains unresolved.");
    if (expectedRead === "project_sources_read") throw new Error("Source Apply keeps its existing source-based reconciliation flow. Use Check saved source outcome for that effect.");
    const supported = new Set(["app_invitations_list", "database_execute", "project_inspect", "release_read", "modules_read", "path_read", "domain_read"]);
    if (!supported.has(expectedRead)) throw new Error(`The documented ${expectedRead} read-back is not available in this owner action. Its outcome remains unresolved.`);
    if (expectedRead === "app_invitations_list" && permissions.manage_users !== true) throw new Error("Current session_inspect.can.manage_users permission is not granted for app_invitations_list. No read-back was sent.");
    let args: Record<string, unknown>;
    if (expectedRead === "database_execute") {
      const { isBoundedReadOnlySelect } = await import("./agent/platform-tools");
      if (!current()) throw new Error("The selected owner, project or conversation changed. No read-back was sent.");
      if (typeof sql !== "string" || !isBoundedReadOnlySelect(sql)) throw new Error("Enter one read-only SELECT with a numeric LIMIT from 1 to 1000 that inspects the affected rows.");
      args = { projectId: project.id, operation: "query", input: { sql } };
    } else if (expectedRead === "release_read") {
      const planId = effect.intent?.planId;
      if (!planId) throw new Error("This release effect predates plan-bound read-back. Use the original release plan to inspect its receipt.");
      args = { projectId: project.id, planId };
    } else {
      args = { projectId: project.id };
    }
    const evidence = await platformMcp.call(expectedRead, args);
    if (expectedRead === "release_read" && !(evidence as { receipt?: unknown })?.receipt) {
      throw new Error("Konae has no confirmed receipt for that release plan yet.");
    }
    if (!current()) throw new Error("The selected owner, project or conversation changed while the read was in progress. Its evidence is not attached to the new selection.");
    return { tool: expectedRead, args, evidence };
  };

  const confirmDurableEffectRead = async (conversationId: string, effect: DurableEffectReceipt, read: { tool: string; args: Record<string, unknown> }, isCurrent: () => boolean) => {
    const current = () => effectReadIsCurrent(isCurrent);
    if (!current()) throw new Error("The selected owner, project or conversation changed. No observation was recorded.");
    if (effect.state !== "unknown") throw new Error("The receipt is no longer awaiting observation. Refresh history before confirming.");
    const session = await platformMcp.call<{ can?: Record<string, unknown> }>("session_inspect", {});
    const permissions = checkEffectPermissions(current, "No observation was recorded.", session);
    const expectedRead = await recoveryReadTool(effect);
    if (!current()) throw new Error("The selected owner, project or conversation changed. No observation was recorded.");
    if (expectedRead !== read.tool) throw new Error("platform_guide rules changed. Refresh the evidence before confirming this observation.");
    if (read.tool === "app_invitations_list" && permissions.manage_users !== true) throw new Error("Current session_inspect.can.manage_users permission is not granted. No observation was recorded.");
    const expectedProjectId = project.id;
    if (read.args.projectId !== expectedProjectId) throw new Error("The read-back arguments no longer target the open project.");
    const execution = observeAgentCall({ ...effect, projectId: expectedProjectId, conversationId });
    const result = await platformMcp.callForAgent(read.tool, read.args, execution);
    if (!current()) throw new Error("The selected owner, project or conversation changed while recording the observation. Reopen its history to inspect the receipt.");
    return result;
  };

  useEffect(() => {
    agentRef.current?.retarget(project);
  }, [project.id, project.manifest, project.files]);

  useEffect(() => {
    agentRef.current?.configure(agentSession);
  }, [agent, agentSession]);

  useEffect(() => () => agentRef.current?.dispose(), []);

  useEffect(() => {
    const follow = () => {
      const next = parseRoute(window.location.pathname);
      const here = routeRef.current;
      if (next.screen === "editor" && here.screen === "editor" && next.projectId === here.projectId) {
        const place = placeFromHash(window.location.hash);
        if (place?.section) setSettingsSection(place.section);
        show(place?.panel ?? "preview");
        return;
      }
      invalidateProjectSelection();
      setRoute(next);
    };
    window.addEventListener("popstate", follow);
    return () => window.removeEventListener("popstate", follow);
  }, []);

  useEffect(() => () => invalidateProjectSelection(), []);

  useEffect(() => {
    if (route.screen !== "editor") { invalidateProjectSelection(); return; }
    if (route.projectId === project.id && activeProjectSelection.current === route.projectId
      && (!sources.hasSources(project.id) || sources.isLoaded(project.id))) return;
    const selectionVersion = ++projectSelectionVersion.current;
    const target = projects.find((item) => item.id === route.projectId);
    if (!target) {
      if (!missing.some((item) => item.id === route.projectId)) {
        setRoute({ screen: "not-found", what: "project", path: window.location.pathname });
      }
      return;
    }
    if (sources.hasSources(target.id) && !sources.isLoaded(target.id)) {
      setLoadingProjectId(target.id);
      setProjectLoadError("");
      const controller = new AbortController();
      void loadProjectSelection(target.id, selectionVersion, controller.signal);
      return () => controller.abort();
    }
    acceptProjectSelection(target, selectionVersion);
  }, [route, projects, project.id, sources]);

  const arrival = useRef<PanelId>(initialEntry);
  const seenProject = useRef<string | null>(null);
  useEffect(() => {
    if (route.screen !== "editor" || !("projectId" in route) || !projects.some((item) => item.id === route.projectId)) {
      seenProject.current = null;
      return;
    }
    if (seenProject.current === route.projectId) return;
    seenProject.current = route.projectId;
    const linked = placeFromHash(window.location.hash);
    const target = linked?.panel ?? arrival.current;
    setSettingsSection(linked?.section ?? "general");
    arrival.current = "preview";
    setStage("preview");
    show(target);
    if (compact && target === "agent") requestAnimationFrame(() => requestAnimationFrame(() => document.getElementById("agent-start")?.focus()));
  }, [route]);

  useEffect(() => {
    if (route.screen !== "editor") return;
    window.history.replaceState(window.history.state, "", `${window.location.pathname}${window.location.search}${hashForPlace(stage, settingsSection)}`);
  }, [route, stage, settingsSection]);

  const installRecoverySources = (id: string, revision: number, saved: MiniAppProject) => {
    sources.markPublished(id, revision, saved);
    projectRef.current = saved;
    setProject(saved);
  };

  const startLinkedRecoveryAttempt = async () => {
    const review = staleRecoveryReview;
    if (!review || !review.checkpointId || !durableRecoveryStaging) return;
    try {
      const observed = await sources.observeSaved(project.id);
      if (!observed.project) throw new Error("Current saved sources could not be read for the linked attempt.");
      const { createDurableConversation } = await import("./agent/durable-storage");
      installRecoverySources(project.id, observed.revision, observed.project);
      const created = await createDurableConversation(project.id, ownerSession.ownerId);
      stagedParentCheckpointRef.current = review.checkpointId;
      const key = `konae:durable-recovery:${ownerSession.ownerId}:${project.id}`;
      localStorage.setItem(key, created.id);
      showRecoveryConversation(created.id);
      resetRecoveryAgent();
      setOperationError("");
      const handle = await ensureAgent();
      if (!handle) throw new Error("The linked attempt could not be initialized.");
      setStaleRecoveryReview(null);
      setDurableApplyBlocked(false);
    } catch (error) {
      setOperationError(errorText(error));
    }
  };

  const restoreDurableCheckpoint = async (parentConversationId: string, checkpointId: string, sequence: number) => {
    if (restoreInFlightRef.current || !durableRecoveryStaging || !ownerSession.ownerId) return;
    restoreInFlightRef.current = true;
    const expectedProjectId = project.id;
    const expectedOwnerId = ownerSession.ownerId;
    const expectedSelectionVersion = projectSelectionVersion.current;
    const expectedRoute = { screen: routeRef.current.screen, projectId: "projectId" in routeRef.current ? routeRef.current.projectId : undefined };
    const expectedWorkspaceGeneration = workspaceGeneration.current;
    let createdConversationId: string | null = null;
    const selectionIsCurrent = () => projectRef.current.id === expectedProjectId
      && ownerSession.ownerId === expectedOwnerId
      && projectSelectionVersion.current === expectedSelectionVersion
      && workspaceGeneration.current === expectedWorkspaceGeneration
      && routeRef.current.screen === expectedRoute.screen
      && ("projectId" in routeRef.current ? routeRef.current.projectId : undefined) === expectedRoute.projectId;
    try {
      const [{ readDurableCheckpoint, readDurableBlob, readDurableLease, createDurableConversation }, { openDurableHistory }, { recoverCheckpoint }] = await Promise.all([
        import("./agent/durable-storage"), import("./agent/durable-engine"), import("./agent/durable-checkpoints"),
      ]);
      if (!selectionIsCurrent()) throw new Error("The owner or project changed before restoration. Nothing was restored.");
      const observed = await sources.observeSaved(expectedProjectId);
      if (!observed.project) throw new Error("Current saved sources could not be read. No restored conversation was created.");
      const lease = await readDurableLease(expectedProjectId, parentConversationId, expectedOwnerId);
      if (lease.live) throw new Error("This project still has a live writer. Ask it to stop and release before restoring a checkpoint.");
      if (lease.unresolvedEffects) throw new Error("A project write has an unresolved outcome. Observe it through its documented read-back before restoring a branch.");
      const selected = await readDurableCheckpoint({ projectId: expectedProjectId, conversationId: parentConversationId, ownerId: expectedOwnerId }, checkpointId);
      if (!selected || selected.sequence !== sequence) throw new Error("The selected checkpoint changed or is no longer available. Nothing was restored.");
      const historical = await openDurableHistory(expectedProjectId, parentConversationId, expectedOwnerId, sequence);
      let modelContext: any;
      try {
        if (historical.prefixSequence !== sequence) throw new Error("The selected checkpoint has no exact native context boundary.");
        if (!historical.conversation) throw new Error("The selected checkpoint's native conversation context is unavailable.");
        modelContext = await historical.conversation.context((await import("@earendil-works/chord/context")).BACKGROUND_CONTEXT);
      } finally { await historical.close(); }
      const recovered = await recoverCheckpoint(selected, (digest: string) => readDurableBlob({ projectId: expectedProjectId, conversationId: parentConversationId, ownerId: expectedOwnerId }, digest), { revision: observed.revision, files: { files: observed.project.files, encodings: observed.project.encodings } }, async (through: number) => through === sequence ? { ...modelContext, sequence } : null);
      if (!recovered.readable || !recovered.modelContext || !Array.isArray((recovered.modelContext as any).messages)) throw new Error(recovered.error ?? "The exact model context for this checkpoint could not be reconstructed.");
      if (!recovered.scratch || !recovered.scratch.files) throw new Error("The selected checkpoint's candidate files could not be verified.");
      const rechecked = await sources.observeSaved(expectedProjectId);
      if (!rechecked.project || rechecked.revision !== observed.revision) throw new Error("Saved sources changed while the checkpoint was being restored. Reload the current project and choose again.");
      const freshLease = await readDurableLease(expectedProjectId, parentConversationId, expectedOwnerId);
      if (freshLease.live || freshLease.unresolvedEffects) throw new Error("Project execution state changed while restoring. No branch was created; resolve the current lease or write first.");
      if (!selectionIsCurrent()) throw new Error("The owner or project changed while the checkpoint was being restored. No branch was created.");
      installRecoverySources(expectedProjectId, rechecked.revision, rechecked.project);
      const created = await createDurableConversation(expectedProjectId, expectedOwnerId, fetch, `Restore from ${parentConversationId.slice(0, 8)}`);
      createdConversationId = created.id;
      if (!selectionIsCurrent()) throw new Error("The owner or project changed before the restored branch could be opened.");
      stagedParentConversationRef.current = parentConversationId;
      stagedParentCheckpointRef.current = checkpointId;
      stagedRestoreSeedRef.current = {
        messages: (recovered.modelContext as any).messages,
        candidate: { ...recovered.scratch.files },
        encodings: recovered.scratch.encodings,
        sourceRevision: rechecked.revision,
        provenance: { parentConversationId, parentCheckpointId: checkpointId, parentSequence: sequence } };
      const key = `konae:durable-recovery:${expectedOwnerId}:${expectedProjectId}`;
      localStorage.setItem(key, created.id);
      showRecoveryConversation(created.id);
      setDurableHistoryOpen(false);
      resetRecoveryAgent();
      if (!selectionIsCurrent()) throw new Error("The owner or project changed before the restored branch could be activated.");
      const handle = await ensureAgent();
      if (!handle) throw new Error("The restored proposal branch could not be initialized.");
      if (!selectionIsCurrent()) throw new Error("The owner or project changed while opening the restored branch.");
      setRestoredProposalReview({ sourceRevision: rechecked.revision, files: stagedCheckpointDiff(rechecked.project, recovered.scratch), provenance: { parentConversationId, parentCheckpointId: checkpointId, parentSequence: sequence } });
      setOperationError(`Restored as a new proposal from checkpoint ${checkpointId}. Its files are compared with current saved revision ${rechecked.revision}; only candidate files changed. External outcomes and records remain in the parent conversation.`);
    } catch (error) {
      if (createdConversationId) {
        try {
          const { readDurableConversation, deleteDurableConversation } = await import("./agent/durable-storage");
          const created = await readDurableConversation(expectedProjectId, createdConversationId, expectedOwnerId);
          if (created.lastSeq === 0) await deleteDurableConversation(expectedProjectId, createdConversationId, expectedOwnerId);
        } catch {}
      }
      setOperationError(errorText(error));
    } finally {
      restoreInFlightRef.current = false;
    }
  };

  const redoRestoredProposal = async () => {
    const provenance = restoredProposalReview?.provenance;
    if (!provenance) return;
    const { readDurableLease } = await import("./agent/durable-storage");
    try {
      const lease = await readDurableLease(project.id, provenance.parentConversationId, ownerSession.ownerId);
      if (lease.live) {
        setDurableHistoryOpen(true);
        throw new Error("A browser still holds the project writer lease. Use Conversation history → Ask it to stop and release, then choose Redo again.");
      }
      await restoreDurableCheckpoint(provenance.parentConversationId, provenance.parentCheckpointId, provenance.parentSequence);
    } catch (error) { setOperationError(errorText(error)); }
  };

  const applyAgentProposal = async (proposal: AgentProposal): Promise<boolean | { applied: false; message: string; preserveProposal: true }> => {
    const applied = applyProposal(project, proposal);
    if (!applied) return false;
    const approvedPreview = proposalPreview?.proposal === proposal ? proposalPreview : null;
    if (!approvedPreview || !hostLifecycle.isProposalReady(approvedPreview.id)) return false;
    let next = applied.project;
    if (durableRecoveryRef.current && agentRef.current?.recordDisposition) {
      const expectedRevision = durableSourceRevisionRef.current ?? sources.revision(project.id);
      if (expectedRevision === undefined) return false;
      const applyCallId = crypto.randomUUID();
      const applyExecution = agentRef.current.execution?.(applyCallId) ?? undefined;
      try {
        await agentRef.current.assertExecution?.();
        if (!applyExecution) throw new Error("Shared execution identity is unavailable.");
        const session = await platformMcp.callForAgent<{ can?: Record<string, unknown> }>("session_inspect", {}, { ...applyExecution, callId: `${applyCallId}-permissions` });
        if (session.can?.write !== true) throw new Error("session_inspect.can.write is no longer granted. Apply was not sent.");
      } catch (error) { return { applied: false, preserveProposal: true, message: error instanceof Error ? error.message : "Shared execution is no longer active." }; }
      try { await agentRef.current.recordDisposition("applied-unsaved", proposal.files); }
      catch (error) {
        setDurableApplyBlocked(true);
        const message = `Apply was not sent because its checkpoint was not acknowledged. The saved sources are unchanged. ${errorText(error)}`;
        setOperationError(message);
        return { applied: false, preserveProposal: true, message };
      }
      let saveError: unknown;
      let revision: number | null = null;
      try {
        await agentRef.current.assertExecution?.();
        revision = await sources.saveExpected(next, expectedRevision, applyExecution);
      } catch (error) { saveError = error; }
      let observed: Awaited<ReturnType<typeof sources.observeSaved>> | null = null;
      try { observed = await sources.observeSaved(project.id, applyExecution ? agentRef.current.execution?.(crypto.randomUUID(), applyCallId) ?? undefined : undefined); }
      catch (error) { saveError ??= error; }
      const { reconcileInterruptedApply } = await import("./agent/durable-checkpoints");
      const reconciled = await reconcileInterruptedApply(
        { sourcesRevision: expectedRevision, base: { files: project.files, encodings: project.encodings }, scratch: { files: next.files, encodings: next.encodings } },
        observed?.project ? { revision: observed.revision, files: observed.project } : null);
      if (reconciled !== "saved" || !observed?.project || (revision !== null && observed.revision !== revision)) {
        const disposition = reconciled === "unchanged" ? "proposal" : reconciled === "conflict" ? "stale" : "apply-unknown";
        let dispositionError: unknown;
        try { await agentRef.current.recordDisposition(disposition, proposal.files); }
        catch (error) { dispositionError = error; }
        let message: string;
        if (reconciled === "conflict" && observed?.project) {
          let checkpointId = stagedParentCheckpointRef.current ?? "";
          try {
            const conversationId = new URLSearchParams(window.location.search).get("conversation") ?? localStorage.getItem(`konae:durable-recovery:${ownerSession.ownerId}:${project.id}`) ?? "";
            if (conversationId) {
              const { readLatestDurableCheckpoint } = await import("./agent/durable-storage");
              checkpointId = (await readLatestDurableCheckpoint({ projectId: project.id, conversationId, ownerId: ownerSession.ownerId }))?.checkpointId ?? checkpointId;
            }
          } catch {}
          const reason = "Saved sources changed while Apply was in flight. The old candidate remains inspectable; start a linked attempt from current saved sources without merging it.";
          setStaleRecoveryReview({ checkpointId, reason, files: stagedCheckpointDiff(project, next) });
          setDurableApplyBlocked(true);
          installRecoverySources(project.id, observed.revision, observed.project);
          setPreviewProject(observed.project);
          recordSavedSnapshot(observed.project);
          setOperationError(reason);
          message = reason;
        } else if (reconciled === "unknown" || dispositionError) {
          setDurableApplyBlocked(true);
          message = `Apply outcome is unobserved. Do not retry until current saved sources have been read back and the conversation checkpoint is reconciled. ${saveError ? errorText(saveError) : ""}${dispositionError ? ` ${errorText(dispositionError)}` : ""}`;
          setOperationError(message);
        } else {
          setDurableApplyBlocked(false);
          message = `Apply was not saved; read-back confirms the base revision is still current, so the proposal remains ready for review. ${saveError ? errorText(saveError) : ""}`;
          setOperationError(message);
        }
        return { applied: false, preserveProposal: true, message };
      }
      next = observed.project;
      durableSourceRevisionRef.current = observed.revision;
      sources.markPublished(project.id, observed.revision, observed.project);
      setDurableApplyBlocked(false);
      setStaleRecoveryReview(null);
      try { await agentRef.current.recordDisposition("saved", proposal.files, { revision: observed.revision, project: observed.project }); }
      catch (error) { setOperationError(`Saved sources were read back at revision ${observed.revision}, but the saved lifecycle checkpoint did not receive acknowledgement. Recovery will reconcile it on reopen. ${errorText(error)}`); }
      recordSavedSnapshot(next);
    }
    const hostApplied = await hostLifecycle.applyProposal(approvedPreview.id, previewHostSource(next, previewSearchSource(next)));
    if (!hostApplied) return false;
    setProposalPreview(null);
    setProposalPreparation(null);
    setProject(next);
    previewBuildVersion.current++;
    setPreviewFailure(null);
    setPreviewProject(approvedPreview.project);
    agentRef.current?.reseed(next.files, next.encodings);
    if (applied.changedFiles[0] && isEditorFile(applied.changedFiles[0])) {
      selectFile(applied.changedFiles[0]);
    }
    return true;
  };

  const agentThread = useAgentThread({
    ensureAgent,
    agent,
    sessionConfig: agentSession,
    keyStore,
    threadResetToken,
    keyVersion,
    onApply: applyAgentProposal, onDiscard: async () => { const proposal = agentRef.current?.proposal();
      try {
        if (proposal && agentRef.current?.recordDisposition) await agentRef.current.recordDisposition("discarded", proposal.files);
        else agentRef.current?.discard();
      } catch (error) {
        const message = `Discard could not be saved to conversation history. The proposal and Preview remain available. ${errorText(error)}`;
        setOperationError(message);
        throw new Error(message);
      }
      await hostLifecycle.discardProposal(proposalPreview?.id);
      setProposalPreview(null);
      setProposalPreparation(null);
    }, providers: PROVIDERS, draftKey: project.id, draftStorage: workspaceStorage });

  useEffect(() => {
    const proposal = agentThread.state.proposal;
    const clearPreview = () => {
      void hostLifecycle.discardProposal(proposalPreview?.id);
      setProposalPreview(null);
      setProposalPreparation(null);
    };
    if (staleRecoveryReview || agentThread.footer.kind !== "validated" || !proposal) return clearPreview();
    if (proposalPreview?.proposal === proposal && hostLifecycle.isProposalReady(proposalPreview.id)) return;
    const candidate = proposalPreviewProject(project, proposal);
    if (!candidate) return clearPreview();
    let current = true;
    setProposalPreview(null);
    setProposalPreparation({ proposal });
    setOperationError("");
    const id = `proposal:${project.id}:${crypto.randomUUID()}`;
    const recoveredCandidate = recoveredProposalRef.current;
    void (async () => {
      try {
        const compiled = await buildPreviewProject(candidate);
        if (!current) return;
        const prepareHost = recoveredCandidate ? hostLifecycle.prepareRecoveredProposal.bind(hostLifecycle) : hostLifecycle.prepareProposal.bind(hostLifecycle);
        const host = await prepareHost(id, previewHostSource(candidate, previewSearchSource(candidate)));
        if (!host || !current) {
          await hostLifecycle.discardProposal(id);
          return;
        }
        setProposalPreview({ id, proposal, project: compiled });
        setProposalPreparation(null);
        if (recoveredCandidate) {
          recoveredProposalRef.current = false;
          setOperationError(RECOVERED_PREVIEW_RESET_NOTICE);
        }
        if (!compact) setStage("preview");
      } catch (error) {
        if (current) setProposalPreparation({ proposal, error: errorText(error) });
        await hostLifecycle.discardProposal(id);
      }
    })();
    return () => {
      current = false;
      void hostLifecycle.discardProposal(id);
    };
  }, [agentThread.footer.kind, agentThread.state.proposal, project, hostLifecycle, staleRecoveryReview]);

  const activeProposalPreview = proposalPreview?.project.id === project.id
    && proposalPreview.proposal === agentThread.state.proposal
    && hostLifecycle.isProposalReady(proposalPreview.id) ? proposalPreview : null;
  const buildFailure = !activeProposalPreview && previewFailure?.projectId === project.id ? previewFailure : null;
  const activePreviewProject = activeProposalPreview?.project ?? appliedPreview;
  const activeRuntimeHost = activeProposalPreview ? hostLifecycle.proposalHost ?? hostLifecycle.appliedHost : hostLifecycle.appliedHost;
  const hostRef = useRuntimeBridge(previewFrame, activeRuntimeHost);
  const activePreviewId = activeProposalPreview?.id ?? project.id;
  const previewProblems = usePreviewProblems(hostRef, activePreviewId);
  const proposalReady = Boolean(activeProposalPreview);
  const proposalError = proposalPreparation?.proposal === agentThread.state.proposal ? proposalPreparation.error : undefined;

  const previewDocument = useMemo(() => activePreviewProject ? createPreviewDocument(activePreviewProject) : "", [activePreviewProject]);
  const previewDocumentKey = useMemo(() => documentFingerprint(previewDocument), [previewDocument]);

  const resetProject = () => {
    const fresh = resetWorkspaceProject(project);
    hostLifecycle.appliedHost.reset();
    void hostLifecycle.discardProposal();
    setProject(fresh);
    previewBuildVersion.current++;
    setPreviewFailure(null);
    setPreviewProject(fresh);
    setThreadResetToken((token) => token + 1);
    selectFile("app.js");
  };

  const exportProject = async () => {
    setExporting(true);
    setOperationError("");
    setExportAhead(false);
    try {
      const { createProjectExport, exportedMessage } = await import("./lib/export-project");
      const result = await createProjectExport(project, activeDeployment?.id);
      downloadBlob(result.blob, result.filename);
      toast(exportedMessage(result.filename, Boolean(activeDeployment), result.sourcesAhead, result.sourcesOnly));
      if (result.sourcesAhead) setExportAhead(true);
    } catch (error) {
      setOperationError(`Export failed: ${errorText(error)}`);
    } finally {
      setExporting(false);
    }
  };

  const exportDatabase = async () => {
    const bytes = databaseTarget === "deployed" && deployedDatabase
      ? await deployedDatabase.exportDatabase() : await hostRef.current.exportDatabase();
    const suffix = databaseTarget === "deployed" ? ".deployed" : "";
    downloadBlob(new Blob([bytes as BlobPart], { type: "application/vnd.sqlite3" }), `${project.slug}${suffix}.sqlite`);
  };

  function settlePlatformConfirmation(confirmed: boolean) {
    resolvePlatformConfirmation.current?.(confirmed);
    resolvePlatformConfirmation.current = null;
    setPlatformConfirmation(null);
  }

  function settleAgentPublish(outcome: PublishOutcome, request = agentPublishRequest.current) {
    if (!request || agentPublishRequest.current !== request) return;
    agentPublishRequest.current = null;
    request.resolve(outcome);
  }

  function showDeployDialog() {
    const pending = pendingPublications.current.get(project.id);
    setDeployment(pending?.observed?.receipt ?? null);
    setDeployError(pending?.message ?? "");
    setDeployErrorCode(undefined);
    setDeployOpen(true);
    refreshOwnerSession();
    if (!pending || publishing) return;
    setPublishing(true);
    void pending.readBack().then(() => {
      if (projectRef.current.id === project.id) {
        setDeployError("");
        setOperationError((current) => current === pending.message ? "" : current);
      }
    }, (error) => { recordPublicationReadbackFailure(project.id, pending, error); }).finally(() => setPublishing(false));
  }

  function closeDeployDialog() {
    if (publishing) return;
    settleAgentPublish(deployError ? { status: "failed", error: deployError } : { status: "declined" });
    setDeployOpen(false);
  }

  function recordPublicationReadbackFailure(projectId: string, pending: PublicationReadback, error: unknown) {
    const detail = errorText(error);
    pending.message = pending.observed
      ? `Deployment ${pending.observed.receipt.url} was confirmed and read back. Do not repeat release. The project source baseline still needs reconciliation: ${detail}`
      : detail;
    pendingPublications.current.set(projectId, pending);
    if (projectRef.current.id === projectId) {
      setDeployError(pending.message);
      setOperationError(pending.message);
    }
    return pending.message;
  }

  const deploy = async (visibility: DeploymentVisibility, access?: InitialAccess) => {
    if (publishing || pendingPublications.current.has(project.id)) return;
    const request = agentPublishRequest.current;
    const sharedAgent = durableRecoveryStaging && durableRecoveryRef.current ? agentRef.current : null;
    const sharedBaseRevision = durableSourceRevisionRef.current;
    const agentPublish = request?.shared === true;
    const publishCallId = request?.callId ?? crypto.randomUUID();
    const sourceSaveExecution = agentPublish ? agentRef.current?.execution?.(`${publishCallId}-sources`) ?? undefined : undefined;
    let publication: PublicationReadback | undefined;
    setPublishing(true);
    setDeployError("");
    try {
      const buildPolicy = await platformMcp.call<{ managedBuilds?: boolean; can?: { publish?: boolean } }>("session_inspect");
      if (buildPolicy.can?.publish !== true) throw new Error("This session cannot publish the project.");
      const reviewed = buildPolicy.managedBuilds ? managedBuild.reviewed : undefined;
      if (buildPolicy.managedBuilds && !reviewed) throw new Error("Build the current candidate and open its review before publishing.");
      let observedSourcesRevision: number;
      if (reviewed) {
        const observed = await managedBuild.readCurrent(project);
        observedSourcesRevision = observed.observedSourcesRevision;
      } else {
        synchronized.current.set(project.id, JSON.stringify(project));

        if (agentPublish) {
          await agentRef.current?.assertExecution?.();
          const permissionIdentity = agentRef.current?.execution?.(`${publishCallId}-permissions`);
          if (!permissionIdentity) throw new Error("Shared execution identity is unavailable for publication.");
          const session = await platformMcp.callForAgent<{ can?: Record<string, unknown> }>("session_inspect", {}, permissionIdentity);
          if (session.can?.publish !== true || session.can?.write !== true) throw new Error("session_inspect.can.publish or session_inspect.can.write changed while Deploy was open. Nothing was published.");
          const expected = sources.revision(project.id);
          if (expected === undefined || !sourceSaveExecution) throw new Error("Shared execution identity is unavailable for the source save.");
          observedSourcesRevision = await sources.saveExpected(project, expected, sourceSaveExecution);
          if (observedSourcesRevision > expected) {
            const saveReadback = agentRef.current?.execution?.(`${publishCallId}-sources-save-readback`, `${publishCallId}-sources`);
            if (!saveReadback) throw new Error("The source save advanced but its documented project_sources_read read-back is unavailable. Publishing is stopped until the saved Project is observed.");
            const observed = await sources.observeSaved(project.id, saveReadback);
            if (!observed.project || observed.revision !== observedSourcesRevision || !sameProjectSourceFiles(project, observed.project)) throw new Error("The source save advanced, but project_sources_read did not confirm its exact files and revision. Publishing is stopped; keep the current proposal and reconcile saved sources.");
          }
        } else observedSourcesRevision = await sources.save(project);
        serverSnapshots.current.set(project.id, JSON.stringify(project));
      }
      const confirmSchema = (change: SchemaChange) => new Promise<boolean>((resolve) => setSchemaChange({ change, resolve }));
      let sharedReleaseExecution: AgentExecution | undefined;
      const fencedClient = agentPublish ? {
        call: async <T,>(name: string, args: object = {}, signal?: AbortSignal): Promise<T> => {
          if (name === "release_apply") {
            await agentRef.current?.assertExecution?.();
            const execution = agentRef.current?.execution?.(publishCallId);
            if (!execution) throw new Error("Shared execution identity is unavailable for publication.");
            sharedReleaseExecution = execution;
            return platformMcp.callForAgent<T>(name, args, execution, signal);
          }
          if (name === "release_read" && sharedReleaseExecution) {
            return platformMcp.callForAgent<T>(name, args, { ...sharedReleaseExecution, callId: crypto.randomUUID(), observesCallId: publishCallId }, signal);
          }
          return platformMcp.call<T>(name, args, signal);
        },
        upload: platformMcp.upload.bind(platformMcp), cancel: platformMcp.cancel.bind(platformMcp) } : undefined;
      const publish = async (): Promise<PublishedRelease<DeploymentReceipt>> => {
        if (reviewed) {
          return publishReviewedProject(fencedClient ?? platformMcp, {
            projectId: project.id, review: reviewed, readCurrent: () => managedBuild.readCurrent(project), confirm: confirmSchema,
          });
        }
        const deployment = deploymentsRef.current[project.id];
        const initialModules = deployment ? undefined : access
          ? { ...project.modules, auth: { ...project.modules?.auth, ...access, on: true } }
          : project.modules;
        const modules = deployment ? await readModuleStates(deployment.id) : initialModules;
        const artifact = await buildProjectInBrowser({ ...project, manifest: { ...project.manifest, visibility }, modules });
        return deployProject(project, visibility, artifact, confirmSchema, deployment ? undefined : access?.signupPolicy, observedSourcesRevision, initialModules, fencedClient);
      };
      const { plan, receipt, sourcesRevision } = await publish().catch((error: unknown) => {
        if (!(error instanceof ReleaseOutcomeUnknown)) throw error;
        return { plan: error.plan, receipt: null, sourcesRevision: null };
      });
      const sameSharedBase = () => sharedAgent !== null && agentRef.current === sharedAgent
        && projectRef.current.id === project.id && sharedBaseRevision === observedSourcesRevision
        && durableSourceRevisionRef.current === sharedBaseRevision;
      const reconcileSharedSources = agentPublish || sameSharedBase();
      const readback: PublicationReadback = {
        observed: receipt && sourcesRevision !== null ? { receipt, sourcesRevision } : null,
        message: "",
        async readBack(initial = false) {
          if (!readback.observed) {
            let client: Pick<typeof platformMcp, "call"> = platformMcp;
            if (sharedReleaseExecution) {
              const { readDurableEffect } = await import("./agent/durable-storage");
              const { conversationId, callId } = sharedReleaseExecution;
              const effect = await readDurableEffect(project.id, conversationId, callId, ownerSession.ownerId);
              if (!effect || effect.tool !== "release_apply" || (effect.state !== "observed" && effect.state !== "unknown" && effect.state !== "running")) {
                throw new Error("The shared release effect is not available for read-back.");
              }
              if (effect.state !== "observed" && fencedClient) client = fencedClient;
            }
            const observed = isReviewedReleasePlan(plan)
              ? await readReviewedRelease(client, plan) : await readRelease<DeploymentReceipt>(client, plan);
            if (!observed) throw new ReleaseOutcomeUnknown(plan, "Konae has no confirmed receipt for this plan yet.");
            if (receipt && !matchesDeploymentReceipt(receipt, observed.receipt)) {
              throw new Error("Published deployment did not match the release receipt.");
            }
            readback.observed = observed;
          }
          const { receipt: record, sourcesRevision: confirmedSourcesRevision } = readback.observed;
          const currentRelease = await platformMcp.call<{ deployment: DeploymentReceipt | null; sourcesRevision: number }>("project_inspect", { projectId: project.id });
          const live = currentRelease.deployment;
          setDeployments((current) => {
            if (live) return { ...current, [project.id]: live };
            const updated = { ...current };
            delete updated[project.id];
            return updated;
          });
          if (projectRef.current.id === project.id) setDeployment(live);
          if (currentRelease.sourcesRevision !== confirmedSourcesRevision || !matchesDeploymentReceipt(record, live)) {
            pendingPublications.current.delete(project.id);
            if (projectRef.current.id === project.id) setConflictedProject(project.id);
            return;
          }
          if (reconcileSharedSources) {
            const authorize = initial && agentPublish;
            const execution = authorize ? sharedAgent?.execution?.(`${publishCallId}-released-sources-readback`) : undefined;
            if (authorize && !execution) throw new Error("The Deployment was confirmed, but its saved source baseline could not be read back. Do not repeat release; reconcile the Project sources first.");
            const observed = await sources.observeSaved(project.id, execution ?? undefined);
            if (!observed.project || observed.revision !== confirmedSourcesRevision || !sameProjectSourceFiles(project, observed.project)) {
              throw new Error(`The Deployment was confirmed, but source read-back did not match the exact published files and revision ${confirmedSourcesRevision}. Do not repeat release; inspect current Project sources before continuing.`);
            }
            if (sameSharedBase() || (agentPublish && agentRef.current === sharedAgent)) sharedAgent?.adoptSavedBaseline?.(observed.project, observed.revision);
          }
          const { initialSettings, ...savedProject }: CandidateProject = project;
          const releasedProject = { ...savedProject, manifest: record.manifest };
          sources.markPublished(project.id, confirmedSourcesRevision, releasedProject);
          recordSavedSnapshot(releasedProject);
          const original = JSON.stringify(project);
          setProject((current) => current.id === project.id && JSON.stringify(current) === original ? releasedProject : current);
          setProjects((current) => current.map((item) => item.id === project.id && JSON.stringify(item) === original ? releasedProject : item));
          if (projectRef.current.id === project.id) setExportAhead(false);
          pendingPublications.current.delete(project.id);
        } };
      publication = readback;
      await readback.readBack(true);
      const record = readback.observed?.receipt;
      if (!record) throw new Error("The confirmed release receipt is missing.");
      settleAgentPublish({ status: "published", url: record.url, visibility: record.manifest.visibility }, request);
    } catch (error) {
      if (error instanceof SchemaChangeDeclined) return;
      if (isSignedOutError(error)) refreshOwnerSession();
      const detail = errorText(error);
      setDeployError(detail);
      setDeployErrorCode(error instanceof McpError ? error.refusal?.code : undefined);
      if (publication) {
        const message = recordPublicationReadbackFailure(project.id, publication, error);
        const record = publication.observed?.receipt;
        settleAgentPublish(record
          ? { status: "published", url: record.url, visibility: record.manifest.visibility }
          : { status: "failed", error: message }, request);
      }
    } finally {
      setPublishing(false);
    }
  };

  const openEditorRoute = (projectId: string) => {
    invalidateProjectSelection();
    const next = { screen: "editor" as const, projectId };
    setRoute(next);
    pushRoute(next);
  };

  const leftProject = useRef<string | undefined>(undefined);
  if (route.screen === "editor") leftProject.current = route.projectId;
  const goToProjects = () => {
    invalidateProjectSelection();
    const next = { screen: "projects" as const };
    setRoute(next);
    pushRoute(next);
  };

  const retryProjectLoad = () => {
    if (route.screen !== "editor") return;
    const projectId = route.projectId;
    retryLoadController.current?.abort();
    const controller = new AbortController();
    retryLoadController.current = controller;
    const selectionVersion = ++projectSelectionVersion.current;
    setProjectLoadError("");
    void loadProjectSelection(projectId, selectionVersion, controller.signal).finally(() => {
      if (retryLoadController.current === controller) retryLoadController.current = null;
    });
  };

  const openProject = (projectId: string, entry: EditorDoor = "preview") => {
    const next = projects.find((item) => item.id === projectId);
    if (!next) { if (missing.some((item) => item.id === projectId)) openEditorRoute(projectId); return; }
    arrival.current = entry;
    if (!sources.hasSources(projectId) || sources.isLoaded(projectId)) {
      setProject(next);
      resetProjectControls(entry === "code" ? "app.js" : "index.html");
    }
    openEditorRoute(next.id);
  };

  const createProject = async (name: string, template: TemplateId | "scratch" = defaultTemplate, description?: string, design?: DesignChoice, motif?: Motif) => {
    const selection = projectSelectionVersion.current;
    try {
      const { project: next, entry, notice } = await createSavedProject(workspaceStorage, sources, projects, name, template, description, design, motif);
      onWorkspaceNotice(notice);
      recordSavedSnapshot(next);
      setProjects((current) => [...current, next]);
      if (projectSelectionVersion.current !== selection || routeRef.current.screen !== "projects") return;
      arrival.current = entry;
      setProject(next);
      setPreviewProject(next);
      resetProjectControls("app.js");
      openEditorRoute(next.id);
    } catch (cause) {
      onWorkspaceNotice(errorText(cause));
    }
  };

  const deleteProject = async (item: Pick<ProjectEntry, "id" | "sourceError">, name: string) => {
    await sources.deleteProject(item.id, name);
    forgetSettingsDrafts(item.id);
    if (item.sourceError) {
      setMissing((current) => current.filter((entry) => entry.id !== item.id));
    } else {
      synchronized.current.delete(item.id);
      setProjects((current) => current.filter((entry) => entry.id !== item.id));
    }
    setDeployments((current) => {
      const { [item.id]: _removed, ...rest } = current;
      return rest;
    });
  };

  const setActionAccess = (name: string, access: RuntimeActionAccess) => {
    let parsed: { actions?: Record<string, { access?: string }> };
    try {
      parsed = JSON.parse(project.files["actions.json"] ?? emptyActionSource);
    } catch {
      setOperationError("actions.json is not valid JSON, so who can run it cannot be changed from here.");
      return;
    }
    if (!parsed.actions?.[name]) return;
    parsed.actions[name].access = access;
    const source = JSON.stringify(parsed, null, 2);
    try {
      parseServerActionSource(source);
    } catch (error) {
      setOperationError(errorText(error));
      return;
    }
    const next = {
...project, files: {...project.files, "actions.json": source }, updatedAt: Date.now() };
    setProject(next);
    setPreviewProject(next);
  };

  const setVisibility = (visibility: "public" | "private") => {
    const changed = <T extends MiniAppProject | null>(current: T): T => current?.id === project.id
      ? { ...current, manifest: { ...current.manifest, visibility }, updatedAt: Date.now() } : current;
    setProject(changed);
    setPreviewProject(changed);
    setProjects((all) => all.map(changed));
    setDeployments((all) => {
      const live = all[project.id];
      return live && live.manifest.visibility !== visibility ? { ...all, [project.id]: { ...live, manifest: { ...live.manifest, visibility } } } : all;
    });
  };

  if (route.screen === "not-found") return <NotFound what={route.what} path={route.path} />;

  if (screen === "projects") {
    return <><ProjectDashboard projects={projects} deployments={deployments} ownerSession={ownerSession} missing={missing} notice={workspaceNotice} onDeleteProject={deleteProject} onOpenProject={openProject} onCreateProject={createProject} modelConnected={agentThread.live} returnFocusTo={leftProject.current} />
      {localAttachment !== null && <Suspense fallback={null}><LocalHistoryAttachmentDialog attachment={localAttachment} projects={projects} sources={sources} ownerId={ownerSession.ownerId} onClose={() => { (window as { konaeLocalAttachmentDismissed?: boolean }).konaeLocalAttachmentDismissed = true; setLocalAttachment(null); }} onAttached={(conversationId) => {
        sessionStorage.removeItem("konae:local-history-attachment:v1"); setLocalAttachment(null); toast(`Local history attached as conversation ${conversationId}. Its files remain a proposal checkpoint; saved sources were not changed.`);
      }} /></Suspense>}
    </>;
  }

  if (screen === "editor" && missing.some((item) => item.id === route.projectId)) return <main className="platform-page"><div className="platform-main"><section className="platform-card" aria-live="polite"><h1>Could not open this app</h1><p role="alert">This app has no readable app/ source folder. The editor did not replace its files.</p><Button onClick={() => window.location.reload()}>Try again</Button><Button variant="secondary" onClick={goToProjects}>Projects</Button></section></div></main>;

  if (screen === "editor" && loadingProjectId === route.projectId) {
    return <main className="platform-page"><div className="platform-main"><section className="platform-card" aria-live="polite"><h1>{projectLoadError ? "Could not open this project" : "Opening project"}</h1>{projectLoadError ? <><p role="alert">{projectLoadError}</p><Button onClick={retryProjectLoad}>Try again</Button></> : <p>Loading the app files…</p>}<Button variant="secondary" onClick={goToProjects}>Back to Projects</Button></section></div></main>;
  }

  const signInHref = platformAccessHref(window.location.pathname);

  const actionsRefusal = actionReadout(project.files["actions.json"] ?? emptyActionSource, project.manifest.visibility).refusal;
  const quietDeploy = sameAsLive === true || (asCreated && agentThread.draft.trim() !== "");
  const sections: { id: PanelId; label: string; icon: typeof Code2 }[] = [
    { id: "preview", label: "Preview", icon: Play },
    { id: "agent", label: "Describe", icon: Sparkles },
    { id: "code", label: "Files", icon: Code2 },
    { id: "data", label: "Data", icon: Database },
    { id: "files", label: "Uploads", icon: FolderOpen },
    { id: "activity", label: "What happened", icon: Activity },
    { id: "settings", label: "Settings", icon: Settings2 }];
  const compactTool = shownSection === "preview" || shownSection === "agent" ? "code" : shownSection;
  const navItems: TabBarItem<PanelId>[] = sections
    .filter((section) => !(section.id === "agent" && wide))
    .filter(({ id }) => !compact || id === "preview" || id === "agent" || id === compactTool)
    .map((section) => {
      const Icon = section.icon;
      return {
        id: section.id,
        label: section.label,
        icon: <Icon size={14} aria-hidden="true" />,
        tabId: `section-${section.id}`,
        badge: section.id === "code" && actionsRefusal ? "refused" : undefined };
    });
  const usageHref = activeDeployment ? `/usage?deployment=${encodeURIComponent(activeDeployment.id)}` : "/usage";

  const reveal = show;

  const openRefusal = () => {
    const current = projectRef.current;
    const source = current.files["actions.json"] ?? emptyActionSource;
    if (current.files["actions.json"] === undefined) setProject({ ...current, ...createFile(current, "actions.json", emptyActionSource), updatedAt: Date.now() });
    const spot = refusedSpot(source, actionReadout(source, projectRef.current.manifest.visibility).refusal);
    selectFile("actions.json");
    visit("code");
    reveal("code");
    requestAnimationFrame(() => requestAnimationFrame(() => {
      const editor = editorRef.current;
      if (!editor) return;
      editor.focus();
      const end = spot?.value?.end ?? spot?.index ?? 0;
      editor.setSelectionRange(end, end);
      const before = editor.value.slice(0, end).split("\n");
      const style = getComputedStyle(editor);
      const height = parseFloat(style.lineHeight) || 20;
      editor.scrollTop = Math.max(0, (before.length - 1) * height - editor.clientHeight / 3);
      const measure = document.createElement("canvas").getContext("2d");
      if (measure) {
        measure.font = `${style.fontWeight} ${style.fontSize} ${style.fontFamily}`;
        const endX = measure.measureText(before.at(-1) ?? "").width + (parseFloat(style.paddingLeft) || 0);
        editor.scrollLeft = Math.max(0, endX - editor.clientWidth + 48);
      }
    }));
  };

  const filesShowing = shownSection === "code";

  const toggleExplorer = ({ focus = false }: { focus?: boolean } = {}) => {
    if (explorerOpen && filesShowing) {
      closeExplorer();
      return;
    }
    if (compact) setSelectedPath(activeFile);
    setExplorerOpen(true);
    if (!filesShowing) reveal("code");
    if (focus) requestAnimationFrame(() => document.getElementById("explorer-new-file")?.focus());
  };

  const runtimeProblems = previewProblems.filter((problem) => problem.kind === "error" || problem.kind === "unhandledrejection").length;
  const schemaProblem = previewProblems.find((problem) => problem.kind === "schema");

  const fileLead = ["actions.json", "schema.sql", "index.html", "styles.css", "app.js"];
  const explorerFiles = [...new Set([...Object.keys(project.files), ACTION_CONTRACT_MARKDOWN])].sort((a, b) => {
    const ai = fileLead.indexOf(a);
    const bi = fileLead.indexOf(b);
    return (ai === -1 ? 99 : ai) - (bi === -1 ? 99 : bi) || a.localeCompare(b);
  });
  const fixedFile = protectedProjectPaths.has(selectedPath) ? `Every app has ${selectedPath}, so it cannot be renamed or deleted` : undefined;
  const canEditSelection = Boolean(selectedPath) && !protectedProjectPaths.has(selectedPath) && selectedPath !== ACTION_CONTRACT_MARKDOWN;

  const search = compact && !treeEdit ? fileSearch.trim().toLowerCase() : "";
  const matches = search ? explorerFiles.filter((file) => file.toLowerCase().includes(search)) : explorerFiles;
  const renaming = treeEdit?.kind === "rename";
  const treeInput = renaming ? "rename-project-path" : "new-project-path";
  const explorerNav = (
    <nav className="explorer-panel" id="file-list" aria-label="Project files"
      onKeyDown={(event) => {
        if (compact && !treeEdit && event.key === "Escape") {
          if (fileSearch) setFileSearch("");
          else closeExplorer();
        }
      }}>
      <div className="explorer-heading">
        {compact && <strong>Project files</strong>}
        <button id="explorer-new-file" aria-label="New file" title="New file" onClick={() => startNewEntry("file")}><FilePlus2 size={12} /></button>
        <button aria-label="New folder" title="New folder" onClick={() => startNewEntry("folder")}><FolderPlus size={12} /></button>
        <button aria-label="Rename selected path" title={fixedFile ?? "Rename selected path"} disabled={!canEditSelection} onClick={startRename}><Pencil size={12} /></button>
        <button aria-label="Delete selected path" title={fixedFile ?? "Delete selected path"} disabled={!canEditSelection} onClick={() => setPendingDelete(selectedPath)}><Trash2 size={12} /></button>
      </div>
      {treeEdit && <div className="explorer-create" key={treeInput}>
        <label htmlFor={treeInput}>{renaming ? `New path for ${selectedPath}` : treeEdit.kind === "file" ? "File path" : "Folder path"}</label>
        <input id={treeInput} autoFocus value={treeEdit.path}
          aria-invalid={treeEdit.error ? true : undefined} aria-describedby={treeEdit.error ? "tree-error" : undefined}
          placeholder={renaming ? undefined : treeEdit.kind === "file" ? "src/features/tasks.ts" : "src/features"}
          onChange={(event) => setTreeEdit({ kind: treeEdit.kind, path: event.target.value })}
          onKeyDown={(event) => { if (event.key === "Enter") submitTreeEdit(); if (event.key === "Escape") setTreeEdit(null); }} />
        <button onClick={submitTreeEdit}>{renaming ? "Rename" : "Create"}</button>
        <button onClick={() => setTreeEdit(null)}>Cancel</button>
        {treeEdit.error && <span id="tree-error" role="alert">{treeEdit.error}</span>}
      </div>}
      {compact && !treeEdit && <label className="file-search">
        <Search size={16} />
        <input type="search" aria-label="Find file" placeholder="Find by name or path" value={fileSearch}
          autoCapitalize="off" autoCorrect="off" spellCheck={false} enterKeyHint="go"
          onChange={(event) => setFileSearch(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter" && !event.nativeEvent.isComposing && matches.length) selectFile(matches[0]);
          }} />
      </label>}
      {!matches.length && <p className="file-no-match" role="status">No matching files</p>}
      <ExplorerTree
        files={matches}
        flat={Boolean(search)}
        directories={project.directories}
        activeFile={activeFile}
        selectedPath={selectedPath}
        iconFor={(path) => fileMetaFor(path).icon}
        noteFor={(path) => path === "actions.json" ? "who may read and write" : path === "schema.sql" ? "the tables" : path === ACTION_CONTRACT_MARKDOWN ? "generated" : ""}
        onSelect={setSelectedPath}
        onOpenFile={selectFile}
      />
    </nav>
  );

  const codePanel: PanelRender = {
    id: "code",
    title: activeMeta.label,
    icon: <Code2 size={11} />,
    actions: (
      <>
        {!compact && <>
          <select className="file-switch" aria-label="Open file" value={activeFile} onChange={(event) => selectFile(event.target.value)}>
            {explorerFiles.map((file) => <option key={file} value={file}>{file}</option>)}
          </select>
          <span className="panel-meta">{activeFile === "actions.json" ? `${listedActions(activeSource)} action${listedActions(activeSource) === 1 ? "" : "s"}` : activeEncoded ? formatBytes(sourceBytes(project, activeFile).length) : `${activeMeta.language} · ${lines} lines`}</span>
        </>}
        <button
          aria-label="File list"
          aria-description={activeFile}
          className={`file-list-toggle ${explorerOpen ? "is-open" : ""}`}
          aria-expanded={explorerOpen}
          aria-controls={explorerOpen ? "file-list" : undefined}
          title="Show the project's files, with New file and New folder (Ctrl+B or Cmd+B)"
          onClick={() => toggleExplorer()}
        >
          {compact
            ? <><activeMeta.icon size={16} /><bdi>{activeFile}</bdi><ChevronDown size={15} /></>
            : <><FolderTree size={11} /> File list</>}
        </button>
        {compact && explorerOpen ? <button onClick={closeExplorer}>Done</button> : (
          <button className="active" onClick={() => runPreview({ show: true })}>
            <Play size={compact ? 14 : 11} fill="currentColor" />
            {activeFile === "schema.sql" || activeFile === "actions.json" ? "Check" : "Run"}
          </button>
        )}
      </>
    ),
    body: (
      <div className={`code-workspace ${explorerOpen ? "has-file-list" : ""}`}>
        {explorerOpen && explorerNav}
        <div className="code-panel">
          {activeFile === "actions.json" && <ActionReadout source={activeSource} visibility={project.manifest.visibility} onJump={openRefusal} />}
          {activeFile !== "actions.json" && actionsRefusal && <Alert tone="danger" className="code-refusal" title="actions.json is refused" action={<Button size="sm" onClick={openRefusal}>{refusedLabel(project.files["actions.json"] ?? "", actionsRefusal)}</Button>}>{actionsRefusal}</Alert>}
          {contractOpen ? <ActionContractView state={actionContract} /> : activeEncoded ? <Alert className="code-not-text" title={`${activeFile} is not text`}>The editor saves its {formatBytes(sourceBytes(project, activeFile).length)} with the app as they are, and cannot change them. To replace it, export the app, put the new file in the folder's app/, and import the folder with Sources only, in Settings &gt; Move the app.</Alert> : <SourceEditor
            key={activeFile} path={activeFile} source={activeSource} lines={lines}
            editorRef={editorRef} positions={positions} compact={compact}
            visible={filesShowing && !(compact && explorerOpen)} onChange={updateFile}
          />}
          {(compact && buildFailure || runtimeProblems > 0 || schemaProblem) && (
            <footer className="editor-status">
              {compact && buildFailure && <button type="button" className="link-button" onClick={() => visit("preview")}>View preview build issue</button>}
              {(runtimeProblems > 0 || schemaProblem) && <span className={schemaProblem ? "is-failing" : ""} title={schemaProblem?.message}>
                <Wifi size={12} /> {schemaProblem ? "schema.sql failed" : `${runtimeProblems} preview error${runtimeProblems === 1 ? "" : "s"}`}
              </span>}
            </footer>
          )}
        </div>
      </div>
) };

  const capabilityPanel = (id: "data" | "files", label: string, icon: ReactNode): PanelRender => ({
    id,
    title: label,
    icon,
    body: visited.has(id) && (
        <CapabilityWorkspace
          fallback={<LoadingBlock label="Loading this panel" rows={4} className="panel-loading" />}
          view={id === "data" ? "database" : id}
          onSignedOut={refreshOwnerSession}
          host={hostRef.current}
          onEditSchema={() => { selectFile("schema.sql"); visit("code"); reveal("code"); }}
          onExportDatabase={() => void exportDatabase()}
          onFilesChanged={() => runPreview()}
          deployedDatabase={deployedDatabase}
          databaseTarget={databaseTarget}
          deployedLabel={activeDeployment?.url.replace(/^https?:\/\//, "")}
          maintenance={activeDeployment?.maintenance}
          onDatabaseTargetChange={setDatabaseTarget}
          projectId={project.id}
          deployment={activeDeployment ? { id: activeDeployment.id, url: activeDeployment.url, visibility: activeDeployment.manifest.visibility } : undefined}
        />
) });

  const testAsAlice = () => {
    activeRuntimeHost.setPreviewActor("alice");
    visit("preview");
    runPreview({ show: true });
    toast("You are Alice in the preview. Add something, then choose Bob under Test as and check what Bob sees.", "info");
  };
  const openSettings = (section: SettingsSection) => { visit("settings", section); reveal("settings"); };
  const renameProject = (name: string) => setProject((current) => ({
    ...current, name, updatedAt: Date.now(),
    ...(activeDeployment ? {} : { slug: freeSlug(name, projects.filter((item) => item.id !== current.id)) }),
  }));
  const firstAccessKey = `${project.id}/${project.manifest.visibility}`;
  const firstAccess = firstAccessChoice?.key === firstAccessKey ? firstAccessChoice.value : { visibility: project.manifest.visibility };
  const settingsPanel: PanelRender = {
    id: "settings",
    title: "Settings",
    icon: <Settings2 size={11} />,
    body: visited.has("settings") && (
        <SettingsWorkspace
          key={project.id}
          fallback={<LoadingBlock label="Loading this panel" rows={4} className="panel-loading" />}
          project={project}
          deployment={activeDeployment}
          otherNames={projects.filter((item) => item.id !== project.id).map((item) => item.name)}
          ownerEmail={ownerSession.email ?? ownerSession.ownerId ?? undefined}
          isFormTemplate={isFormTemplate}
          section={settingsSection}
          onSection={openSettings}
          changes={domainVersion}
          save={{ pending: !saved || Boolean(saveFailure), error: saveError }}
          accessUndeployed={accessNotDeployed(project, activeDeployment)}
          inviteFocus={inviteFocus}
          firstAccess={firstAccess}
          onDelete={() => setDeleteOpen(true)}
          onMaintenance={(on) => setDeployments((current) => current[project.id] && Boolean(current[project.id]!.maintenance) !== on ? { ...current, [project.id]: { ...current[project.id]!, maintenance: on } } : current)}
          onRename={renameProject}
          onSetVisibility={setVisibility}
          onSetAccess={setActionAccess}
          onSaveSearch={(source) => setProject((current) => ({ ...current, updatedAt: Date.now(), files: { ...current.files, "search.json": source } }))}
          onTestAccounts={testAsAlice}
          onDeploy={showDeployDialog}
          onExport={() => activeDeployment ? setConfirmExport(true) : void exportProject()}
          onAddressMoved={(url) => setDeployments((current) => current[project.id] ? { ...current, [project.id]: { ...current[project.id]!, url } } : current)}
          onSignedOut={refreshOwnerSession}
        />
) };

  const activityPanel: PanelRender = {
    id: "activity",
    title: "What happened",
    icon: <Activity size={11} />,
    body: visited.has("activity") && (
        <WhatHappenedView
          fallback={<LoadingBlock label="Loading this panel" rows={4} className="panel-loading" />}
          deployment={activeDeployment ? { id: activeDeployment.id, url: activeDeployment.url } : undefined}
          onOpen={(place) => {
            if (place === "capsule") { selectFile("actions.json"); reveal("code"); return; }
            openSettings(place);
          }}
        />
) };

  const previewTools = (
    <div className="preview-tools" role="group" aria-label="Preview">
      <IconButton label="Desktop preview" aria-pressed={viewport === "desktop"} onClick={() => setViewport("desktop")}><Laptop size={14} /></IconButton>
      <IconButton label="Mobile preview" aria-pressed={viewport === "mobile"} onClick={() => setViewport("mobile")}><Smartphone size={14} /></IconButton>
      <IconButton label="Reload preview" onClick={() => runPreview()}><RefreshCw size={14} /></IconButton>
    </div>
  );

  const previewPanel: PanelRender = {
    id: "preview",
    title: project.name,
    icon: <Play size={12} />,
    body: (
      <div className="preview-panel-body">
        {activePreviewProject && <div className="preview-caption">
          <PreviewActorPicker host={activeRuntimeHost} label="Test as" onChange={() => setPreviewEpoch((value) => value + 1)} />
          <span>{activeDeployment
            ? <>This preview uses test rows. The live app has {liveRows === null ? "its own rows" : `${liveRows} row${liveRows === 1 ? "" : "s"}`}. <button type="button" className="link-button" onClick={() => { setDatabaseTarget("deployed"); visit("data"); }}>See live rows</button></>
            : <>This preview uses test rows. Deploy to give the app its own address and rows.</>}
          {" "}Preview skips private sign-in. Check the published address in a private window.</span>
        </div>}
        {buildFailure && <PreviewBuildNotice
          reason={buildFailure.reason}
          detail={buildFailure.detail}
          publishedUrl={activeDeployment?.url}
          previous={Boolean(activePreviewProject)}
          onRetry={() => runPreview()}
        />}
        {previewProblems.length > 0 && (
          <section className="preview-problems" aria-label="Preview problems">
            <header>
              <CircleAlert size={13} />
              <strong aria-live="polite">{previewProblems.length} problem{previewProblems.length === 1 ? "" : "s"} in the preview</strong>
              <button onClick={() => runPreview()}><RefreshCw size={11} /> Rerun</button>
            </header>
            <div className="preview-problem-details" role="region" aria-label="Problem details" tabIndex={0}>
              <ul>
                {previewProblems.slice(0, 4).map((problem, index) => (
                  <li key={`${problem.kind}:${index}`}>
                    <em>{problemLabels[problem.kind]}</em>
                    <span title={problem.stack || problem.message}>{problem.message}</span>
                    {problem.count > 1 && <small>×{problem.count}</small>}
                  </li>
                ))}
              </ul>
              {previewProblems.length > 4 && <p>{previewProblems.length - 4} more not shown.</p>}
            </div>
          </section>
        )}
        {(!buildFailure || activePreviewProject) && <div className={`preview-canvas ${viewport}`}>
          {activePreviewProject
            ? <iframe key={`${activePreviewId}:${previewEpoch}:${previewDocumentKey}`} ref={setPreviewFrame} title="Mini-app preview" sandbox="allow-scripts allow-forms" srcDoc={previewDocument} />
            : <div className="studio-empty" role="status">Preparing preview…</div>}
        </div>}
      </div>
) };

  const durableHistoryAvailable = Boolean(ownerSession.ownerId && project.id);
  const agentBody = <AgentPanel thread={agentThread} sessionConfig={agentSession} onOpenSettings={() => setSettingsOpen(true)} suggestions={suggestedChanges(project)} proposalReady={proposalReady} proposalError={proposalError} recoverAvailable={durableRecoveryStaging && durableKeyReady} historyAvailable={durableHistoryAvailable} staleRecovery={staleRecoveryReview} restoredProposal={restoredProposalReview} onRedoRestore={() => void redoRestoredProposal()} applyBlocked={durableApplyBlocked} onStartLinkedAttempt={() => void startLinkedRecoveryAttempt()} onOpenHistory={() => setDurableHistoryOpen(true)} />;
  const agentPanel: PanelRender = {
    id: "agent", title: "Describe", icon: <Sparkles size={12} />, body: agentBody };
  const describedRefusal = agentThread.footer.kind === "blocked" && !(rail || shownSection === "agent");
  const openDeploy = showDeployDialog;
  const moreItems: MenuItem[] = [
    ...(compact && managedBuild.enabled ? [{ label: "Build console", icon: <Code2 size={14} />, onSelect: managedBuild.openConsole }] : []),
    ...(compact && activeDeployment ? [{ label: "Open the app", icon: <ExternalLink size={14} />, onSelect: () => { window.open(activeDeployment.url, "_blank", "noopener,noreferrer"); } }] : []),
    { label: exporting ? "Exporting…" : "Export", icon: <Download size={14} />, disabled: exporting, onSelect: () => activeDeployment ? setConfirmExport(true) : void exportProject() },
    { label: "Settings", icon: <Settings2 size={14} />, onSelect: () => openSettings(settingsSection) },
    { label: ownerSession.state === "signed-in" ? "Owner account" : "Owner sign-in", icon: <UserRound size={14} />, onSelect: () => { window.location.href = signInHref; } },
    { label: "Start over from the example…", icon: <RotateCcw size={14} />, danger: true, onSelect: () => setResetOpen(true) }];
  const crumbProjects = switcherProjects(projects, missing, deployments);

  return (
    <div ref={workshop} className={`workshop ${compact ? "is-compact" : ""} ${rail ? "has-rail" : ""} ${railFolded ? "has-rail-strip" : ""} stage-${shownSection}`}>
      <header className="topbar">
        <a className="brand" href="/" aria-label="Konae, projects" onClick={(event) => {
          if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
          event.preventDefault();
          goToProjects();
        }}>
          <img className="konae-mark" src="/favicon.svg" alt="" width="28" height="27" />
          <span>Konae</span>
        </a>

        <div className="topbar-place">
          <ProjectCrumb
            owner={ownerSession.ownerId}
            current={{ id: project.id, name: project.name }}
            projects={crumbProjects}
            onProjects={goToProjects}
            onRename={() => openSettings("general")}
            onOpen={(id) => projects.some((item) => item.id === id) ? openProject(id) : openEditorRoute(id)}
          />
          <AppStatus className="topbar-status" visibility={activeDeployment?.manifest.visibility} draftVisibility={project.manifest.visibility} url={activeDeployment?.url} publishedAt={activeDeployment ? releasedAt(activeDeployment) : undefined} maintenance={activeDeployment?.maintenance} onMaintenance={() => openSettings("general")} />
          {undeployed && <UndeployedMarker className="topbar-changes" onDeploy={openDeploy} />}
        </div>

        <div className="topbar-activity">
          {exporting && <span className="save-state" role="status"><RefreshCw size={12} className="spin" /> Exporting</span>}
          {(!saved || saveFailure) && <span
            className={`save-state ${saveError ? "is-failed" : ""}`}
            title={saveError || undefined}
            role={saveError ? "alert" : "status"}
          >
            {saveError ? <CircleAlert size={12} /> : <RefreshCw size={12} className="spin" />}
            {saveError ? saveFailure?.unanswered ? "Not saved. No answer from Konae, trying again." : "Not saved" : "Saving"}
          </span>}
          {saveError && !sourceConflict && <Button onClick={retrySave} disabled={pendingSaves.current > 0}>Retry save</Button>}
        </div>
        <div className="top-actions">
          {!compact && managedBuild.enabled && <Button onClick={managedBuild.openConsole}>Build console</Button>}
          <Button variant={quietDeploy ? "secondary" : "primary"} className={`deploy-button${quietDeploy ? " is-quiet" : ""}`} aria-label={activeDeployment ? "Deploy changes" : "Deploy"} title={actionsRefusal ? `Deploy is refused: ${actionsRefusal}` : undefined} onClick={openDeploy}><Rocket size={15} aria-hidden="true" /> <span>Deploy{activeDeployment && <span className="deploy-suffix"> changes</span>}</span></Button>
          <Menu label="More" trigger={<><MoreHorizontal size={15} aria-hidden="true" /><span className="more-label">More</span></>} triggerClassName="more-button" items={moreItems} />
          <AccountChip session={ownerSession} href={signInHref} />
        </div>
      </header>

      <nav className="section-bar" aria-label="Workspace sections">
        <TabBar
          label="Sections"
          items={navItems}
          value={shownSection}
          onChange={(id) => visit(id)}
          end={<>
            {!compact && (shownSection === "preview" || shownSection === "code") && previewTools}
            {compact
              ? <Menu label="Tools" align="end" triggerClassName="tools-button" trigger={<><FolderTree size={14} aria-hidden="true" /> Tools</>} items={[
                ...sections.filter((section) => section.id !== "preview" && section.id !== "agent").map((section) => ({ label: section.label, current: shownSection === section.id, onSelect: () => visit(section.id) })),
                { label: "Usage", onSelect: () => { window.location.href = usageHref; } },
              ]} />
              : <a className="usage-link" href={usageHref}><BarChart3 size={14} aria-hidden="true" /> Usage</a>}
          </>}
        />
      </nav>

      <div className="stage-notices" role="region" aria-label="Workspace notices" tabIndex={0}>
        {workspaceNotice && <Alert tone="danger" action={<Button size="sm" onClick={() => onWorkspaceNotice("")}>Dismiss</Button>}>{workspaceNotice}</Alert>}
        {operationError && <Alert tone="danger" action={<Button size="sm" onClick={() => setOperationError("")}>Dismiss</Button>}>{operationError}</Alert>}
        {sourceConflict && <Alert tone="warning" action={<Button size="sm" onClick={() => void reloadConflictingSources()}>Load the saved version</Button>}>This app changed in another tab or through another tool, so your changes here are not saved. Loading the saved version replaces them. Copy what you need first.</Alert>}
        {exportAhead && <Alert tone="warning" title="The export runs your last deploy" action={<Button size="sm" onClick={() => setExportAhead(false)}>Dismiss</Button>}>The folder holds your saved files. An app started from it runs your last deploy. Deploy changes, then export again, to make them match.</Alert>}
        {describedRefusal && agentThread.footer.kind === "blocked" && (
          <Alert tone="danger" title="A check refused the proposed change" action={<Button size="sm" onClick={() => visit("agent")}>Open Describe</Button>}>
            {agentThread.footer.message}{agentThread.footer.detail && <span className="gate-refusal-detail">{agentThread.footer.detail}</span>}
          </Alert>
        )}
        {agentThread.footer.kind === "validated" && agentThread.footer.owner && (
          <Alert tone="warning" title="Apply works. Deploy waits for a secret" action={<Button size="sm" onClick={() => visit("settings", "connections")}>Open Connections</Button>}>
            {agentThread.footer.owner.message}{agentThread.footer.owner.detail && <span className="gate-refusal-detail">{agentThread.footer.owner.detail}</span>}
          </Alert>
        )}
      </div>

      <WorkbenchLayout layout={displayedLayout} compact={compact} onLayoutChange={updateLayout} panels={[codePanel, capabilityPanel("data", "Data", <Database size={11} />), capabilityPanel("files", "Uploads", <FolderOpen size={11} />), settingsPanel, activityPanel, previewPanel, ...(rail ? [] : [agentPanel])]} />

      {rail && (
        <aside className="describe-rail" aria-labelledby="describe-rail-title">
          <header className="describe-rail-head">
            <h2 id="describe-rail-title"><Sparkles size={14} aria-hidden="true" /> Describe</h2>
            <span className="describe-rail-tools">
              <IconButton label="Model settings" onClick={() => setSettingsOpen(true)}><Settings2 size={14} /></IconButton>
              <IconButton id="describe-rail-fold" label="Fold Describe" aria-expanded onClick={() => foldRail(false)}><PanelRightClose size={14} /></IconButton>
            </span>
          </header>
          {agentBody}
        </aside>
      )}
      {railFolded && (
        <aside className="describe-strip" aria-label="Describe">
          <IconButton id="describe-rail-open" label="Open Describe" aria-expanded={false} onClick={() => foldRail(true)}><PanelRightOpen size={14} /></IconButton>
        </aside>
      )}

      <ToastRegion toasts={toasts} onDismiss={(id) => setToasts((current) => current.filter((item) => item.id !== id))} />

      {durableHistoryAvailable && durableHistoryOpen && <Suspense fallback={null}><DurableHistoryDialog projectId={project.id} ownerId={ownerSession.ownerId} open={durableHistoryOpen} onClose={() => setDurableHistoryOpen(false)} onContinue={beginDurableContinue} onReadEffect={prepareDurableEffectRead} onConfirmEffectRead={confirmDurableEffectRead} onRestore={durableRecoveryStaging ? restoreDurableCheckpoint : undefined} canContinue={durableRecoveryStaging} /></Suspense>}
      {localAttachment !== null && <Suspense fallback={null}><LocalHistoryAttachmentDialog attachment={localAttachment} projects={projects} sources={sources} ownerId={ownerSession.ownerId} onClose={() => { (window as { konaeLocalAttachmentDismissed?: boolean }).konaeLocalAttachmentDismissed = true; setLocalAttachment(null); }} onAttached={(conversationId) => {
        sessionStorage.removeItem("konae:local-history-attachment:v1"); setLocalAttachment(null); toast(`Local history attached as conversation ${conversationId}. Its files remain a proposal checkpoint; saved sources were not changed.`);
      }} /></Suspense>}

      <AgentSettingsModal
        open={settingsOpen}
        onClose={() => setSettingsOpen(false)}
        sessionConfig={agentSession}
        onSessionConfigChange={setAgentSession}
        keyStore={keyStore}
        onKeyStoreChange={() => setKeyVersion((version) => version + 1)}
        providers={PROVIDERS}
      />

      {queryDialog && <QueryReviewDialog key={queryDialog.id} {...queryDialog} project={project.name} />}
      {platformConfirmation && <Dialog title="Allow the agent to do this?" description={project.name} onClose={() => settlePlatformConfirmation(false)} footer={<>
        <Button onClick={() => settlePlatformConfirmation(false)}>Cancel</Button>
        <Button variant="primary" onClick={() => settlePlatformConfirmation(true)}>Allow</Button>
      </>}><div className="ui-dialog-body"><p style={{ overflowWrap: "anywhere", whiteSpace: "pre-wrap" }}>{platformConfirmation.summary}</p><p>It runs as you, on this app only, through <code>{platformConfirmation.tool}</code>.</p></div></Dialog>}

      {managedBuild.open && <BuildConsole key={project.id} {...managedBuild.console} onClose={managedBuild.closeConsole}
        initialSettings={activeDeployment ? undefined : <InitialBuildSettings project={project} onChange={(selection) => {
          setProject(current => ({ ...current, ...selection, updatedAt: Date.now() }));
        }} />} />}
      {deleteOpen && <DeleteProjectDialog project={project} published={Boolean(activeDeployment)}
        onClose={() => setDeleteOpen(false)}
        onDelete={(name) => deleteProject({ id: project.id }, name)}
        onDeleted={goToProjects}
        onExport={() => { setDeleteOpen(false); setConfirmExport(true); }} exporting={exporting} />}
      {confirmExport && <ExportAppDialog name={project.name} onClose={() => setConfirmExport(false)} onDownload={() => void exportProject()} />}
      {deployOpen && <DeployDialog
        access={firstAccess} onAccess={(value) => setFirstAccessChoice({ key: firstAccessKey, value })}
        project={project} deployment={deployment} current={activeDeployment} unchanged={sameAsLive}
        isFormTemplate={isFormTemplate} ownerEmail={ownerSession.email} session={ownerSession} signInHref={signInHref}
        managedBuild={managedBuild.managed ? {
          artifactDigest: managedBuild.reviewed?.artifactDigest,
          onOpenBuilds: () => { setDeployOpen(false); managedBuild.openConsole(); },
        } : undefined}
        publishing={publishing} awaitingReadback={pendingPublications.current.has(project.id)}
        error={deployError} errorCode={deployErrorCode}
        onClose={closeDeployDialog} onSignedOut={refreshOwnerSession} onReadback={showDeployDialog}
        onDeploy={(visibility, access) => void deploy(visibility, access)}
        onObserved={(live) => setDeployments((current) => ({ ...current, [project.id]: live }))}
        onOpenContactEmail={() => { setDeployOpen(false); openSettings("general"); }}
        onTestAccounts={() => { closeDeployDialog(); testAsAlice(); }}
        onEditAuth={() => { setDeployOpen(false); openSettings("rules"); }}
        onOpenActions={() => { setDeployOpen(false); openRefusal(); }}
        onOpenSettings={(section) => { setDeployOpen(false); openSettings(section); }}
        onOpenUsers={() => { setDeployOpen(false); setInviteFocus((count) => count + 1); openSettings("users"); }}
        onOpenIntegrations={() => { setDeployOpen(false); openSettings("connections"); }}
      />}
      {schemaChange && <SchemaChangeDialog change={schemaChange.change} onAnswer={(confirmed) => { schemaChange.resolve(confirmed); setSchemaChange(null); }} />}

      <Dialog
        open={resetOpen}
        title={`Start ${project.name} over?`}
        description={`Every file of ${project.name} is replaced by the Shared list example, whatever the app started from, and the test rows and uploads in this browser are deleted. ${project.name} keeps its name and who can open it.${activeDeployment ? " The published app keeps its files, rows and accounts until you deploy." : ""}`}
        onClose={() => setResetOpen(false)}
        footer={<>
          <Button onClick={() => setResetOpen(false)}>Cancel</Button>
          <Button variant="danger" className="reset-confirm" onClick={() => { setResetOpen(false); resetProject(); }}><RotateCcw size={14} /> Start over</Button>
        </>}
      >
        {null}
      </Dialog>

      <Dialog
        open={pendingDelete !== null}
        title={pendingDelete && project.directories.includes(pendingDelete) ? "Delete this folder?" : "Delete this file?"}
        description={describeDelete(project, pendingDelete)}
        onClose={() => setPendingDelete(null)}
        footer={<>
          <Button onClick={() => setPendingDelete(null)}>Cancel</Button>
          <Button variant="danger" onClick={() => pendingDelete && deletePath(pendingDelete)}><Trash2 size={14} /> Delete</Button>
        </>}
      >
        {null}
      </Dialog>
    </div>
  );
}

const problemLabels: Record<string, string> = {
  actions: "actions.json",
  schema: "schema.sql", error: "Runtime error", unhandledrejection: "Unhandled rejection" };

function listedActions(source: string): number {
  try {
    const actions = (JSON.parse(source) as { actions?: unknown }).actions;
    return actions && typeof actions === "object" ? Object.keys(actions).length : 0;
  } catch {
    return 0;
  }
}

function useMediaQuery(query: string): boolean {
  const [matches, setMatches] = useState(() => window.matchMedia(query).matches);
  useEffect(() => {
    const media = window.matchMedia(query);
    const follow = () => setMatches(media.matches);
    follow();
    media.addEventListener("change", follow);
    return () => media.removeEventListener("change", follow);
  }, [query]);
  return matches;
}

function useLiveRowCount(database: HostedDatabaseClient | undefined, active: boolean): number | null {
  const [rows, setRows] = useState<number | null>(null);
  useEffect(() => {
    setRows(null);
  }, [database]);
  useEffect(() => {
    if (!database || !active) return;
    let live = true;
    database.inspectDatabase().then((tables) => { if (live) setRows(tables.reduce((sum, table) => sum + table.totalRows, 0)); }, () => undefined);
    return () => { live = false; };
  }, [database, active]);
  return rows;
}

function refusedLabel(source: string, refusal: string): string {
  const spot = refusedSpot(source, refusal);
  return spot ? `Go to ${spot.action}` : "Go to actions.json";
}

function ActionReadout({ source, visibility, onJump }: { source: string; visibility: "public" | "private"; onJump: () => void }) {
  const { refusal, lines } = actionReadout(source, visibility);
  if (refusal) return <Alert tone="danger" className="action-readout-block" title="Deploy refuses this file" action={refusedSpot(source, refusal) ? <Button size="sm" onClick={onJump}>{refusedLabel(source, refusal)}</Button> : undefined}>{refusal}</Alert>;
  return (
    <details className="action-readout-block">
      <summary>What each action does</summary>
      <p className="action-readout-note">Every list has a row limit, so the app can move to another machine.</p>
      {lines.length > 0 && (
        <ul className="action-readout">
          {lines.map((line) => <li key={line}>{line}</li>)}
        </ul>
      )}
    </details>
  );
}

function describeDelete(project: MiniAppProject, path: string | null): string {
  if (!path) return "";
  if (!project.directories.includes(path)) return `${path} will be removed from the project.`;
  const count = filesUnder(project.files, path).length;
  return count === 0
    ? `${path} is empty. Deleting it removes only the folder.`
    : `${path} and the ${count} file${count === 1 ? "" : "s"} inside it will be removed from the project.`;
}

function projectsWithCurrentDraft({ projects, project }: { projects: MiniAppProject[]; project: MiniAppProject }) {
  return projects.map((item) => item.id === project.id ? project : item);
}

function matchesDeploymentReceipt(receipt: DeploymentReceipt | null, observed?: DeploymentReceipt | null): boolean {
  return Boolean(receipt?.id && observed && receipt.id === observed.id && receipt.projectId === observed.projectId
    && (receipt.artifactVersion === undefined || receipt.artifactVersion === observed.artifactVersion));
}

function AccountChip({ session, href }: { session: OwnerSession; href: string }) {
  const initials = ownerInitials(session);
  const label = session.state === "signed-in"
    ? `Signed in${session.email ? ` as ${session.email}` : ""}. Open owner account`
    : "Owner sign-in";
  return (
    <a className={`avatar account-chip is-${session.state}`} href={href} aria-label={label} title={label}>
      {initials ?? <UserRound size={14} />}
      {session.state === "signed-out" && <span className="account-chip-label">Owner sign-in</span>}
    </a>
  );
}

function downloadBlob(blob: Blob, filename: string) {
  const url = URL.createObjectURL(blob);
  const anchor = document.createElement("a");
  anchor.href = url;
  anchor.download = filename;
  anchor.click();
  URL.revokeObjectURL(url);
}

function fileMetaFor(file: string): { label: string; icon: typeof FileText; language: string } {
  const known = knownFileMeta[file];
  if (known) return known;
  const extension = file.split(".").at(-1)?.toLowerCase();
  const language = extension === "ts" || extension === "tsx" ? "TYPESCRIPT"
    : extension === "css" ? "CSS"
      : extension === "json" ? "JSON"
        : extension === "html" ? "HTML" : extension === "js" || extension === "jsx" ? "JAVASCRIPT" : "TEXT";
  return { label: file, icon: extension === "json" ? FileJson2 : extension === "html" ? FileCode2 : FileText, language };
}

function isEditorFile(file: string): file is EditorFile {
  return Boolean(file);
}

function documentFingerprint(text: string) {
  let hash = 0x811c9dc5;
  for (let index = 0; index < text.length; index++) hash = Math.imul(hash ^ text.charCodeAt(index), 0x01000193);
  return `${text.length.toString(36)}-${(hash >>> 0).toString(36)}`;
}
