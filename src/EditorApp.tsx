import { previewSearchSource } from "./kernel/search-index";
import {
  Activity,
  BarChart3,
  Box,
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
  Settings2,
  ShieldCheck,
  Smartphone,
  Sparkles,
  Trash2,
  UserRound,
  Wifi,
} from "lucide-react";
import { lazy, Suspense, useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent, type ReactNode } from "react";
import { BACKGROUND_CONTEXT } from "@earendil-works/chord/context";
import { PROVIDERS, defaultSessionConfig } from "./agent/catalog";
import { applyProposal, materializeScratchProject } from "./agent/apply";
import type { AgentProposal, AgentSessionConfig } from "./agent/contracts";
import type { KonaeAgentHandle, KonaeAgentOptions, PlatformConfirmation, PublishOutcome } from "./agent/harness";
import { createAgentKeyStore } from "./agent/key-store";
import { Alert, Button, Dialog, IconButton, LoadingBlock, Menu, TabBar, ToastRegion, type MenuItem, type TabBarItem, type ToastItem } from "./components/ui";
import { AppStatus, UndeployedMarker } from "./components/AppStatus";
import { accessNotDeployed, ownerStorage, releasedAt, sameAsDeployed } from "./deployments/deployed-changes";
import { useSourceDigest } from "./deployments/source-digest";
import { BuildConsole } from "./components/BuildConsole";
import { InitialBuildSettings } from "./components/InitialBuildSettings";
import type { CandidateProject } from "./deployments/source-digest-identity";
import { freezeEditorCandidate, useProjectBuilds } from "./components/useProjectBuilds";
import { buildAgentClient, observeBuildEffect } from "./mcp/build-agent-client";
import { ProjectCrumb } from "./components/ProjectCrumb";
import { switcherProjects } from "./components/project-list";
import { suggestedChanges } from "./components/agent-suggestions";
import "./components/workbench.css";
import { AgentPanel } from "./components/AgentPanel";
import type { AppSettingsSection } from "./components/AppSettingsDialog";
import { proposalPreviewProject, type ProposalPreview } from "./components/proposal-preview";
import { AgentSettingsModal } from "./components/AgentSettingsModal";
import { useAgentThread } from "./components/useAgentThread";
import { createSavedProject, forgetCreatedDigest, readCreatedDigest } from "./components/project-draft";
import { focusPanelTab, WorkbenchLayout, type PanelRender } from "./components/WorkbenchLayout";
import { panelIds, stack, stageLayout, type LayoutState, type PanelId } from "./ui/layout";
import { inTextEntry, shortcutFor } from "./ui/shortcuts";
import { DeployDialog } from "./components/DeployDialog";
import { SchemaChangeDialog } from "./components/SchemaChangeDialog";
import { isReviewedReleasePlan, publishReviewedProject, readRelease, readReviewedRelease, ReleaseOutcomeUnknown, SchemaChangeDeclined, type ReleasePlan, type SchemaChange } from "./deployments/release";
import { ExplorerTree } from "./components/ExplorerTree";
import { ActionContractView } from "./components/ActionContractView";
import { useActionContract } from "./components/useActionContract";
import { ACTION_CONTRACT_MARKDOWN } from "./lib/action-contract";
import { isSignedOutError, ownerInitials, platformAccessHref, type OwnerSession } from "./components/owner-session";
import { heldLazy } from "./components/held-lazy";
import { filesUnder, renamePath } from "./components/project-tree";
import { usePreviewProblems } from "./components/usePreviewProblems";
import { ProjectDashboard } from "./components/ProjectDashboard";
import { NotFound } from "./components/NotFound";
import { deployProject, HostedDatabaseClient, readModuleStates, type DeploymentReceipt, type SignupMode } from "./deployments/client";
import { McpError, platformMcp, type AgentExecution } from "./mcp/client";
import { checkFunctionCandidate } from "./mcp/function-candidate";
import type { DurableEffectReceipt } from "./agent/durable-storage";
import { readReleaseFacts } from "./deployments/release-facts";
import type { DeploymentVisibility, RuntimeActionAccess } from "./deployments/manifest";
import { parseServerActionSource } from "./kernel/actions";
import { parseRoute, pushRoute } from "./lib/routing";
import { defaultTemplate, type TemplateId } from "./lib/templates";
import { cloneStarter } from "./lib/starter";
import type { MiniAppProject, ProjectFile } from "./lib/types";
import { isEncoded, sourceBytes, textFiles } from "./lib/source-files";
import { formatBytes } from "./lib/usage";
import { createDirectory, createFile, normalizeProjectPath, protectedProjectPaths, removePath } from "./lib/project-files";
import { actionReadout, emptyActionProgram, refusedSpot } from "./components/action-readiness";
import { loadWorkspaceState, persistWorkspace, resetWorkspaceProject } from "./lib/workspace";
import { ProjectSources, SaveSupersededError, type ProjectMetadata } from "./lib/project-sources";
import { createPreviewDocument } from "./runtime/preview";
import { buildProjectInBrowser, compileProjectInBrowser } from "./runtime/browser-build";
import { useRuntimeBridge } from "./runtime/useRuntimeBridge";
import { ProposalHostLifecycle, RECOVERED_PREVIEW_RESET_NOTICE } from "./runtime/proposal-host";

const WhatHappenedView = heldLazy(() => import("./components/WhatHappenedView").then((module) => module.WhatHappenedView));
const CapabilityWorkspace = heldLazy(() => import("./components/CapabilityWorkspace").then((module) => module.CapabilityWorkspace));
const AppSettingsDialog = heldLazy(() => import("./components/AppSettingsDialog").then((module) => module.AppSettingsDialog));
const DurableHistoryDialog = lazy(() => import("./components/DurableHistoryDialog").then((module) => ({ default: module.DurableHistoryDialog })));
const LocalHistoryAttachmentDialog = lazy(() => import("./components/LocalHistoryAttachmentDialog").then((module) => ({ default: module.LocalHistoryAttachmentDialog })));

type EditorFile = string;
type StagedRecoveryReview = { checkpointId: string; reason: string; files: Array<{ path: string; base?: string; candidate?: string }> };

function stagedCheckpointDiff(base: { files: Record<string, string>; encodings?: Record<string, "base64"> }, scratch: { files: Record<string, string>; encodings?: Record<string, "base64"> }) {
  const paths = new Set([...Object.keys(base.files), ...Object.keys(scratch.files)]);
  return [...paths].sort().filter((path) => base.files[path] !== scratch.files[path] || base.encodings?.[path as never] !== scratch.encodings?.[path as never]).map((path) => ({
    path,
    ...(Object.hasOwn(base.files, path) ? { base: base.files[path] } : {}),
    ...(Object.hasOwn(scratch.files, path) ? { candidate: scratch.files[path] } : {}),
  }));
}

const knownFileMeta: Record<string, { label: string; icon: typeof FileText; language: string }> = {
  "index.html": { label: "index.html", icon: FileCode2, language: "HTML" },
  "styles.css": { label: "styles.css", icon: FileText, language: "CSS" },
  "app.js": { label: "app.js", icon: FileJson2, language: "JAVASCRIPT" },
  "schema.sql": { label: "SQL", icon: Database, language: "SQL" },
  "actions.json": { label: "actions.json", icon: ShieldCheck, language: "SERVER ACTIONS" },
};

const modKey = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent) ? "⌘" : "Ctrl+";

type PublicationReadback = {
  receipt: DeploymentReceipt | null;
  observed: boolean;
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
  const [previewProject, setPreviewProject] = useState(project);
  const appliedPreview = previewProject.id === project.id ? previewProject : null;
  const [loadingProjectId, setLoadingProjectId] = useState("");
  const [projectLoadError, setProjectLoadError] = useState("");
  const [previewEpoch, setPreviewEpoch] = useState(0);
  const [failedPreviewProjectId, setFailedPreviewProjectId] = useState("");
  const [route, setRoute] = useState(() => {
    const requested = parseRoute(window.location.pathname);
    if (requested.screen !== "editor" || loaded.projects.some((item) => item.id === requested.projectId)) return requested;
    if (loaded.missing.some((item) => item.id === requested.projectId)) return requested;
    return { screen: "not-found" as const, what: "project" as const, path: window.location.pathname };
  });
  const screen = route.screen;
  const [activeFile, setActiveFile] = useState<EditorFile>("app.js");
  const [selectedPath, setSelectedPath] = useState("app.js");
  const [newEntry, setNewEntry] = useState<"file" | "folder" | null>(null);
  const [newEntryPath, setNewEntryPath] = useState("");
  const [treeError, setTreeError] = useState("");
  const [renaming, setRenaming] = useState(false);
  const [renameValue, setRenameValue] = useState("");
  const [pendingDelete, setPendingDelete] = useState<string | null>(null);
  const [resetOpen, setResetOpen] = useState(false);
  const [viewport, setViewport] = useState<"desktop" | "mobile">("desktop");
  const [deployOpen, setDeployOpen] = useState(false);
  const [deployment, setDeployment] = useState<DeploymentReceipt | null>(null);
  const [databaseChoice, setDatabaseTarget] = useState<"local" | "deployed" | null>(null);
  const [authView, setAuthView] = useState<"rules" | "users" | "integrations">("rules");
  const [inviteFocus, setInviteFocus] = useState(0);
  const [exporting, setExporting] = useState(false);
  const [publishing, setPublishing] = useState(false);
  const [deployError, setDeployError] = useState("");
  const [deployErrorCode, setDeployErrorCode] = useState<string | undefined>();
  const [schemaChange, setSchemaChange] = useState<{ change: SchemaChange; resolve: (confirmed: boolean) => void } | null>(null);
  const [saved, setSaved] = useState(true);
  const [saveError, setSaveError] = useState("");
  const [sourceConflict, setSourceConflict] = useState(false);
  const [operationError, setOperationError] = useState("");
  const [staleRecoveryReview, setStaleRecoveryReview] = useState<StagedRecoveryReview | null>(null);
  const [restoredProposalReview, setRestoredProposalReview] = useState<{ sourceRevision: number; files: Array<{ path: string; base?: string; candidate?: string }>; provenance: { parentConversationId: string; parentCheckpointId: string; parentSequence: number } } | null>(null);
  const [durableApplyBlocked, setDurableApplyBlocked] = useState(false);
  const [durableHistoryOpen, setDurableHistoryOpen] = useState(false);
  const [localAttachment, setLocalAttachment] = useState<unknown>(null);
  const [pendingDurableContinue, setPendingDurableContinue] = useState("");
  const [settingsOpen, setSettingsOpen] = useState(false);
  const [appSettingsOpen, setAppSettingsOpen] = useState(false);
  const [appSettingsSection, setAppSettingsSection] = useState<AppSettingsSection>("addresses");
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
  const [keyVersion, setKeyVersion] = useState(0);
  const codeTabEscape = useRef(false);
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
      lifecycle: new ProposalHostLifecycle(project.id, {
        schema: project.files["schema.sql"],
        actions: project.files["actions.json"],
        search: previewSearchSource(project),
        fileAccess: project.modules?.files?.fileAccess as "app-users" | undefined,
      }),
    };
  }
  const hostLifecycle = hostLifecycleRef.current.lifecycle;
  useEffect(() => hostLifecycle.retain(), [hostLifecycle]);
  useEffect(() => {
    if (!appliedPreview) return;
    void hostLifecycle.updateAppliedSource({
      schema: appliedPreview.files["schema.sql"],
      actions: appliedPreview.files["actions.json"],
      search: previewSearchSource(appliedPreview),
      fileAccess: appliedPreview.modules?.files?.fileAccess as "app-users" | undefined,
    });
  }, [hostLifecycle, appliedPreview?.files["schema.sql"], appliedPreview?.files["actions.json"], appliedPreview?.files["search.json"], appliedPreview?.modules?.search?.on, appliedPreview?.modules?.files?.fileAccess]);
  const workspaceRef = useRef({ projects, project, deployments, publishing });
  const synchronized = useRef(new Map(loaded.projects.map((item) => [item.id, JSON.stringify(item)])));
  const serverSnapshots = useRef(new Map(loaded.projects.map((item) => [item.id, JSON.stringify(item)])));
  const conflictedRevision = useRef<number | null>(null);
  const previewBuildVersion = useRef(0);
  const workspaceGeneration = useRef(0);
  const projectSelectionVersion = useRef(0);
  const activeProjectSelection = useRef<string | null>(null);
  const retryLoadController = useRef<AbortController | null>(null);
  const routeRef = useRef(route);
  const pendingSaves = useRef(0);
  const failedSave = useRef(false);
  const failedProjects = useRef(new Set<string>());
  const [saveAttempt, setSaveAttempt] = useState(0);
  workspaceRef.current = { projects, project, deployments, publishing };

  useEffect(() => {
    const generation = ++workspaceGeneration.current;
    return () => { if (workspaceGeneration.current === generation) workspaceGeneration.current++; };
  }, []);

  useEffect(() => {
    const saveWorkspaceOnPageExit = () => {
      const current = workspaceRef.current;
      try { persistWorkspace(projectsWithCurrentDraft(current), current.project.id, current.deployments, workspaceStorage); } catch {}
      sources.cancelAll();
    };
    window.addEventListener("pagehide", saveWorkspaceOnPageExit);
    window.addEventListener("beforeunload", saveWorkspaceOnPageExit);
    return () => {
      window.removeEventListener("pagehide", saveWorkspaceOnPageExit);
      window.removeEventListener("beforeunload", saveWorkspaceOnPageExit);
    };
  }, [workspaceStorage, sources]);

  const gutterRef = useRef<HTMLDivElement>(null);
  const editorRef = useRef<HTMLTextAreaElement>(null);
  const keyStore = useMemo(() => createAgentKeyStore(undefined, ownerSession.ownerId), [ownerSession.ownerId]);
  const durableKeyReady = Boolean(keyStore.getKey(agentSession.provider));
  const [explorerOpen, setExplorerOpen] = useState(false);
  const compact = useMediaQuery("(max-width: 900px)");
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
  const [compactPanel, setCompactPanel] = useState<PanelId>("preview");
  const [stage, setStage] = useState<PanelId>("preview");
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
    setAppSettingsOpen(false);
    setPlatformConfirmation(null);
    setExportAhead(false);
    return () => {
      resolvePlatformConfirmation.current?.(false);
      resolvePlatformConfirmation.current = null;
      settleAgentPublish({ status: "declined" });
    };
  }, [project.id]);

  const shownSection: PanelId = compact ? compactPanel : stage === "agent" && wide ? "preview" : stage;
  const displayedLayout: LayoutState = compact
    ? { root: stack(workbenchPanels, workbenchPanels.indexOf(compactPanel)), closed: [], focused: compactPanel }
    : stageLayout(shownSection, { rail, codeShare });
  const updateLayout = (next: LayoutState) => {
    if (compact) {
      if (next.focused) setCompactPanel(next.focused);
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
    if (compact) {
      setCompactPanel(panel);
      return;
    }
    if (panel === "agent" && wide) {
      if (!rail) foldRail(true);
      requestAnimationFrame(() => requestAnimationFrame(() => document.getElementById("agent-composer")?.focus()));
      return;
    }
    setStage(panel);
  };
  const [proposalPreview, setProposalPreview] = useState<ProposalPreview | null>(null);
  const [proposalPreparation, setProposalPreparation] = useState<{ proposal: AgentProposal; error?: string } | null>(null);
  const [previewFrame, setPreviewFrame] = useState<HTMLIFrameElement | null>(null);
  useEffect(() => {
    const preload = () => { for (const panel of [CapabilityWorkspace, WhatHappenedView, AppSettingsDialog]) panel.preload().catch(() => {}); };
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
        setSaveError(error instanceof Error ? error.message : String(error));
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
        void sources.save(item).then(() => { serverSnapshots.current.set(item.id, snapshot); }).catch((error) => {
          if (error instanceof SaveSupersededError) return;
          failedSave.current = true;
          failedProjects.current.add(item.id);
          setSaveError(error instanceof Error ? error.message : String(error));
        }).finally(() => {
          pendingSaves.current--;
          if (pendingSaves.current === 0 && !failedSave.current) setSaved(true);
        });
      }
    }, 500);
    return () => window.clearTimeout(timeout);
  }, [projects, publishing, sources, saveAttempt]);

  useEffect(() => {
    if (!activeDeployment || route.screen !== "editor" || !sources.isLoaded(project.id)) return;
    let active = true;
    const check = async () => {
      let reloadPending = false;
      try {
        const revision = await sources.inspectRevision(project.id);
        if (!active || revision === sources.revision(project.id) || conflictedRevision.current === revision) return;
        const clean = JSON.stringify(projectRef.current) === serverSnapshots.current.get(project.id);
        if (!clean) {
          conflictedRevision.current = revision;
          setSourceConflict(true);
          return;
        }
        const baseline = JSON.stringify(projectRef.current);
        const latest = await sources.reload(project.id);
        reloadPending = true;
        if (!active || !latest.project || projectRef.current.id !== project.id || JSON.stringify(projectRef.current) !== baseline) {
          sources.cancelReload(project.id);
          if (active && projectRef.current.id === project.id) {
            conflictedRevision.current = latest.revision;
            setSourceConflict(true);
          }
          return;
        }
        const compiled = await compilePreviewSnapshot(latest.project);
        if (!active || projectRef.current.id !== project.id || JSON.stringify(projectRef.current) !== baseline) {
          sources.cancelReload(project.id);
          if (active && projectRef.current.id === project.id) {
            conflictedRevision.current = latest.revision;
            setSourceConflict(true);
          }
          return;
        }
        const currentRevision = await sources.inspectRevision(project.id);
        if (!active || projectRef.current.id !== project.id || JSON.stringify(projectRef.current) !== baseline) {
          sources.cancelReload(project.id);
          if (active && projectRef.current.id === project.id) {
            conflictedRevision.current = latest.revision;
            setSourceConflict(true);
            setSaveError("This draft changed while saved sources were loading. Keep this draft or reload saved sources again.");
          }
          return;
        }
        if (currentRevision !== latest.revision) {
          sources.cancelReload(project.id);
          conflictedRevision.current = null;
          return;
        }
        sources.acceptReload(project.id, latest);
        reloadPending = false;
        serverSnapshots.current.set(project.id, JSON.stringify(latest.project));
        synchronized.current.set(project.id, JSON.stringify(latest.project));
        failedProjects.current.delete(project.id);
        failedSave.current = failedProjects.current.size > 0;
        setSaveError("");
        setProject(latest.project);
        setProjects((current) => current.map((item) => item.id === project.id ? latest.project! : item));
        if (compiled) {
          setPreviewProject(compiled);
          setPreviewEpoch((value) => value + 1);
        }
        setSourceConflict(false);
        conflictedRevision.current = null;
      } catch (error) {
        if (reloadPending) sources.cancelReload(project.id);
        if (active && isSignedOutError(error)) refreshOwnerSession();
      }
    };
    const timer = window.setInterval(() => { void check(); }, 2500);
    void check();
    return () => { active = false; window.clearInterval(timer); };
  }, [activeDeployment?.id, project.id, refreshOwnerSession, route.screen, sources]);

  const reloadConflictingSources = async () => {
    const id = project.id;
    const generation = workspaceGeneration.current;
    const baseline = JSON.stringify(projectRef.current);
    try {
      const latest = await sources.reload(id);
      if (!latest.project || projectRef.current.id !== id || JSON.stringify(projectRef.current) !== baseline) {
        sources.cancelReload(id);
        if (projectRef.current.id === id) {
          conflictedRevision.current = latest.revision;
          setSourceConflict(true);
          setSaveError("This draft changed while saved sources were loading. Keep this draft or reload saved sources again.");
        }
        return;
      }
      const compiled = await compilePreviewSnapshot(latest.project);
      if (projectRef.current.id !== id || JSON.stringify(projectRef.current) !== baseline) {
        sources.cancelReload(id);
        conflictedRevision.current = latest.revision;
        setSourceConflict(true);
        setSaveError("This draft changed while saved sources were loading. Keep this draft or reload saved sources again.");
        return;
      }
      const currentRevision = await sources.inspectRevision(id);
      if (generation !== workspaceGeneration.current || projectRef.current.id !== id || JSON.stringify(projectRef.current) !== baseline) {
        sources.cancelReload(id);
        if (generation === workspaceGeneration.current && projectRef.current.id === id) {
          conflictedRevision.current = latest.revision;
          setSourceConflict(true);
          setSaveError("This draft changed while saved sources were loading. Keep this draft or reload saved sources again.");
        }
        return;
      }
      if (currentRevision !== latest.revision) {
        sources.cancelReload(id);
        conflictedRevision.current = null;
        setSourceConflict(true);
        return;
      }
      sources.acceptReload(id, latest);
      serverSnapshots.current.set(id, JSON.stringify(latest.project));
      synchronized.current.set(id, JSON.stringify(latest.project));
      failedProjects.current.delete(id);
      failedSave.current = failedProjects.current.size > 0;
      setSaveError("");
      setProject(latest.project);
      setProjects((current) => current.map((item) => item.id === id ? latest.project! : item));
      if (compiled) {
        setPreviewProject(compiled);
        setPreviewEpoch((value) => value + 1);
      }
      setSourceConflict(false);
      conflictedRevision.current = null;
    } catch (error) {
      sources.cancelReload(id);
      setSaveError(`Could not reload saved sources: ${error instanceof Error ? error.message : String(error)}`);
    }
  };

  const retrySave = () => {
    if (pendingSaves.current) return;
    for (const id of failedProjects.current) { sources.retry(id); synchronized.current.delete(id); }
    failedProjects.current.clear();
    failedSave.current = false;
    setSaveError("");
    setSaveAttempt((value) => value + 1);
  };

  useEffect(() => {
    if (gutterRef.current) gutterRef.current.scrollTop = editorRef.current?.scrollTop ?? 0;
  }, [activeFile]);

  useEffect(() => {
    const shortcut = (event: KeyboardEvent) => {
      const action = shortcutFor({
        key: event.key,
        metaKey: event.metaKey,
        ctrlKey: event.ctrlKey,
        inTextEntry: inTextEntry(event.target),
      });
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
      show(target);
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
      void import("./components/AppSettingsDialog");
    }, 600);
    return () => window.clearTimeout(timer);
  }, [screen]);

  useEffect(() => {
    if (!compact || shownSection !== "code") return;
    document.querySelector(".compact-file-list [aria-current='page']")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  }, [compact, shownSection, activeFile]);

  const updateFile = (value: string) => {
    if (contractOpen) return;
    setProject((current) => isEncoded(current, activeFile) ? current : {
      ...current,
      updatedAt: Date.now(),
      files: { ...current.files, [activeFile]: value },
    });
  };

  const addTreeEntry = () => {
    if (!newEntry) return;
    if (!newEntryPath.trim()) {
      setTreeError(newEntry === "file" ? "Enter a file path, for example src/tasks.js." : "Enter a folder path, for example src/features.");
      return;
    }
    try {
      const current = projectRef.current;
      const tree = { files: current.files, directories: current.directories, encodings: current.encodings };
      const next = newEntry === "file" ? createFile(tree, newEntryPath) : createDirectory(tree, newEntryPath);
      const path = normalizeProjectPath(newEntryPath) ?? "";
      setProject({ ...current, ...next, updatedAt: Date.now() });
      if (newEntry === "file") setActiveFile(path);
      setSelectedPath(path);
      setNewEntry(null);
      setNewEntryPath("");
      setTreeError("");
    } catch (error) {
      setTreeError(error instanceof Error ? error.message : String(error));
    }
  };

  const startNewEntry = (kind: "file" | "folder") => {
    const folder = project.directories.includes(selectedPath) ? `${selectedPath}/` : "";
    setRenaming(false);
    setNewEntry(kind);
    setNewEntryPath(folder);
    setTreeError("");
  };

  const startRename = () => {
    if (!selectedPath || protectedProjectPaths.has(selectedPath)) return;
    setNewEntry(null);
    setRenaming(true);
    setRenameValue(selectedPath);
    setTreeError("");
  };

  const renameSelectedPath = () => {
    try {
      const current = projectRef.current;
      const from = selectedPath;
      const next = renamePath({ files: current.files, directories: current.directories, encodings: current.encodings }, from, renameValue);
      const to = normalizeProjectPath(renameValue) ?? from;
      const moved = (path: string) => path === from ? to : path.startsWith(`${from}/`) ? `${to}${path.slice(from.length)}` : path;
      setProject({ ...current, ...next, updatedAt: Date.now() });
      setActiveFile((file) => moved(file));
      setSelectedPath(to);
      setRenaming(false);
      setTreeError("");
    } catch (error) {
      setTreeError(error instanceof Error ? error.message : String(error));
    }
  };

  const deletePath = (path: string) => {
    if (!path || protectedProjectPaths.has(path)) return;
    const current = projectRef.current;
    setProject({
      ...current,
      ...removePath({ files: current.files, directories: current.directories, encodings: current.encodings }, path),
      updatedAt: Date.now(),
    });
    if (activeFile === path || activeFile.startsWith(`${path}/`)) setActiveFile("app.js");
    setSelectedPath("app.js");
    setPendingDelete(null);
  };

  const compilePreviewSnapshot = async (snapshot: MiniAppProject): Promise<MiniAppProject | null> => {
    const version = ++previewBuildVersion.current;
    setFailedPreviewProjectId("");
    setOperationError("");
    try {
      const compiled = await compileProjectInBrowser(snapshot);
      if (version !== previewBuildVersion.current) return null;
      return {
        ...snapshot,
        files: { ...snapshot.files, "index.html": compiled.body, "styles.css": compiled.styles, "app.js": compiled.script },
      };
    } catch (error) {
      if (version === previewBuildVersion.current) {
        setFailedPreviewProjectId(snapshot.id);
        setOperationError(`Build failed: ${error instanceof Error ? error.message : String(error)}`);
      }
      return null;
    }
  };

  const isCurrentProjectSelection = (projectId: string, version: number) =>
    version === projectSelectionVersion.current
    && routeRef.current.screen === "editor"
    && routeRef.current.projectId === projectId;

  const invalidateProjectSelection = () => {
    projectSelectionVersion.current++;
    previewBuildVersion.current++;
    activeProjectSelection.current = null;
    retryLoadController.current?.abort();
    retryLoadController.current = null;
  };

  const acceptProjectSelection = (loadedProject: MiniAppProject, selectionVersion: number, fromSourceLoad = false) => {
    if (!isCurrentProjectSelection(loadedProject.id, selectionVersion)) return;
    activeProjectSelection.current = loadedProject.id;
    if (fromSourceLoad) {
      setProjects((current) => current.map((item) => item.id === loadedProject.id ? loadedProject : item));
      synchronized.current.set(loadedProject.id, JSON.stringify(loadedProject));
      serverSnapshots.current.set(loadedProject.id, JSON.stringify(loadedProject));
    }
    setProject(loadedProject);
    void compilePreviewSnapshot(loadedProject).then((compiled) => {
      if (compiled && activeProjectSelection.current === loadedProject.id
        && isCurrentProjectSelection(loadedProject.id, selectionVersion)
        && projectRef.current.id === loadedProject.id
        && JSON.stringify(projectRef.current) === JSON.stringify(loadedProject)) {
        setPreviewProject(compiled);
        setPreviewEpoch((value) => value + 1);
      }
    });
    setThreadResetToken((token) => token + 1);
    setActiveFile("app.js");
    setSelectedPath("app.js");
    setDatabaseTarget(null);
    setLoadingProjectId("");
    setProjectLoadError("");
  };

  const runPreview = ({ show: reveal = false }: { show?: boolean } = {}) => {
    setOperationError("");
    const snapshot = project;
    void compilePreviewSnapshot(snapshot)
      .then((compiled) => {
        if (!compiled || JSON.stringify(projectRef.current) !== JSON.stringify(snapshot)) return;
        setPreviewProject(compiled);
        setPreviewEpoch((value) => value + 1);
        if (reveal && shownSection !== "code") show("preview");
      })
      .catch((error) => setOperationError(`Build failed: ${error instanceof Error ? error.message : String(error)}`));
  };

  useEffect(() => {
    if (sources.hasSources(project.id)) return;
    let cancelled = false;
    setOperationError("");
    const snapshot = project;
    void compilePreviewSnapshot(snapshot).then((compiled) => {
      if (!cancelled && compiled && projectRef.current.id === snapshot.id && JSON.stringify(projectRef.current) === JSON.stringify(snapshot)) setPreviewProject(compiled);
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
      void import("./components/AppSettingsDialog");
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
      const snapshot = JSON.stringify(next);
      serverSnapshots.current.set(next.id, snapshot);
      synchronized.current.set(next.id, snapshot);
      if (projectRef.current !== before) return;
      projectRef.current = next;
      setProject(next);
      agentRef.current?.reseed(next.files, next.encodings);
      toast("Dependency changes saved.");
    },
  });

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
          let lateApplyCandidate: any = null;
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
            const savedRevision = observedAtOpen.revision;
            const restoreSeedAtOpen = stagedRestoreSeedRef.current;
            if (restoreSeedAtOpen && restoreSeedAtOpen.sourceRevision !== savedRevision) throw new Error("Saved sources changed while restoring this checkpoint. Its candidate remains in the parent history; restore again against the current source base.");
            recoveredSavedReadback = { revision: observedAtOpen.revision, project: observedAtOpen.project };
            sources.markPublished(projectId, savedRevision, observedAtOpen.project);
            setProject(observedAtOpen.project);
            projectRef.current = observedAtOpen.project;
            selectedProject = observedAtOpen.project;
            let base = { files: { ...observedAtOpen.project.files }, encodings: observedAtOpen.project.encodings };
            let committedScratch = { ...base.files };
            let committedEncodings = base.encodings ?? {};
            let pendingScratch = { ...committedScratch };
            let pendingEncodings = committedEncodings;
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
                    provenance: restoreProvenance,
                  });
                }
                historicalGate = recovered.historicalGate as import("./agent/contracts").ValidationResult | undefined;
                candidateId = recovered.candidateId;
                if (recovered.readable && latest.sequence === info.lastSeq) {
                  if (recovered.status === "applied-unsaved" || recovered.status === "apply-unknown") lateApplyCandidate = recovered;
                  let acceptedSavedApply = false;
                  if ((recovered.status === "applied-unsaved" || recovered.status === "apply-unknown") && recovered.stale) {
                    const outcome = await reconcileInterruptedApply(recovered, { revision: observedAtOpen.revision, files: observedAtOpen.project });
                    if (outcome === "saved") {
                      checkpointStatus = "saved";
                      dispositionAfterInitialize = "saved";
                      lateApplyCandidate = recovered;
                      acceptedSavedApply = true;
                      durableSourceRevisionRef.current = observedAtOpen.revision;
                      base = { files: { ...observedAtOpen.project.files }, encodings: observedAtOpen.project.encodings };
                      committedScratch = { ...base.files };
                      committedEncodings = base.encodings ?? {};
                      pendingScratch = { ...committedScratch };
                      pendingEncodings = committedEncodings;
                    } else {
                      parentCheckpointId = latest.checkpointId;
                      const reason = "The interrupted Apply conflicts with current saved sources. This immutable candidate remains inspectable; start a linked attempt from current saved sources without merging it.";
                      setStaleRecoveryReview({ checkpointId: latest.checkpointId, reason, files: stagedCheckpointDiff(recovered.base, recovered.scratch) });
                      setOperationError(reason);
                      setDurableApplyBlocked(true);
                      requiresLinkedAttempt = true;
                      conversationId = "";
                      info = null;
                    }
                  } else if (recovered.stale) {
                    parentCheckpointId = latest.checkpointId;
                    const reason = "Saved sources advanced. This immutable candidate remains inspectable; start a linked attempt from current saved sources without merging it.";
                    setStaleRecoveryReview({ checkpointId: latest.checkpointId, reason, files: stagedCheckpointDiff(recovered.base, recovered.scratch) });
                    setOperationError(reason);
                    setDurableApplyBlocked(true);
                    requiresLinkedAttempt = true;
                    conversationId = "";
                    info = null;
                  }
                  if (info && !acceptedSavedApply) {
                    if (["working", "proposal", "applied-unsaved", "apply-unknown"].includes(recovered.status)) {
                      recoveredEncodings = recovered.scratch.encodings ?? {};
                      recoveredBinaryFiles = Object.fromEntries(Object.entries(recovered.scratch.files).filter(([path]) => recovered.scratch.encodings?.[path as never] === "base64"));
                      recoveredFiles = Object.fromEntries(Object.entries(recovered.scratch.files).filter(([path]) => recovered.scratch.encodings?.[path as never] !== "base64"));
                      committedScratch = { ...recovered.scratch.files };
                      pendingScratch = { ...committedScratch };
                      committedEncodings = recovered.scratch.encodings ?? {};
                      pendingEncodings = committedEncodings;
                      checkpointStatus = recovered.status;
                      durableSourceRevisionRef.current = recovered.sourcesRevision;
                    }
                    const sourceText = textFiles(observedAtOpen.project);
                    if (recovered.status === "proposal" || recovered.status === "applied-unsaved" || recovered.status === "apply-unknown" || JSON.stringify(recovered.scratch.files) !== JSON.stringify(sourceText)) {
                      recoveredProposalRef.current = true;
                      setOperationError(RECOVERED_PREVIEW_RESET_NOTICE);
                    }
                    if (recovered.status === "applied-unsaved" || recovered.status === "apply-unknown") {
                      const result = await reconcileInterruptedApply(recovered, { revision: observedAtOpen.revision, files: observedAtOpen.project });
                      if (result === "saved") { checkpointStatus = "saved"; dispositionAfterInitialize = "saved"; lateApplyCandidate = recovered; }
                      else if (result === "unchanged") { checkpointStatus = "proposal"; dispositionAfterInitialize = "proposal"; }
                      else {
                        parentCheckpointId = latest.checkpointId;
                        const reason = "The interrupted Apply conflicts with current saved sources. This immutable candidate remains inspectable; start a linked attempt from current saved sources without merging it.";
                        setStaleRecoveryReview({ checkpointId: latest.checkpointId, reason, files: stagedCheckpointDiff(recovered.base, recovered.scratch) });
                        setOperationError(reason);
                        setDurableApplyBlocked(true);
                        requiresLinkedAttempt = true;
                        conversationId = "";
                        info = null;
                      }
                    }
                  }
                } else {
                  parentCheckpointId = latest.checkpointId;
                  const reason = recovered.error ?? "Saved sources or conversation history advanced. This immutable candidate remains inspectable; start a linked attempt from current saved sources without merging it.";
                  setStaleRecoveryReview({ checkpointId: latest.checkpointId, reason, files: stagedCheckpointDiff(recovered.base, recovered.scratch) });
                  setOperationError(reason);
                  setDurableApplyBlocked(true);
                  requiresLinkedAttempt = true;
                  conversationId = "";
                  info = null;
                }
              } else if (info.lastSeq === 0) {
                parentCheckpointId = stagedParentCheckpointRef.current ?? undefined;
                parentConversationId = stagedParentConversationRef.current ?? undefined;
                if (restoreSeed) {
                  recoveredFiles = Object.fromEntries(Object.entries(restoreSeed.candidate).filter(([path]) => restoreSeed.encodings?.[path] !== "base64"));
                  recoveredBinaryFiles = Object.fromEntries(Object.entries(restoreSeed.candidate).filter(([path]) => restoreSeed.encodings?.[path] === "base64"));
                  recoveredEncodings = restoreSeed.encodings ?? {};
                  committedScratch = { ...restoreSeed.candidate };
                  committedEncodings = restoreSeed.encodings ?? {};
                  pendingScratch = { ...restoreSeed.candidate };
                  pendingEncodings = committedEncodings;
                }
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
              base = { files: { ...observedAtOpen.project.files }, encodings: observedAtOpen.project.encodings };
              committedScratch = { ...base.files };
              committedEncodings = base.encodings ?? {};
              pendingScratch = { ...committedScratch };
              pendingEncodings = committedEncodings;
              checkpointStatus = "working";
              if (parentCheckpointId) {
                const updated = new URL(window.location.href);
                updated.searchParams.set("conversation", conversationId);
                history.replaceState(null, "", updated);
              }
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
                const observed = await sources.observeSaved(projectId, {
                  projectId, conversationId, executorId: pending.executorId, generation: pending.generation,
                  callId: crypto.randomUUID(), observesCallId: pending.callId,
                });
                if (!observed.project) throw new Error("The authorized source read-back did not return the saved project. Its outcome remains unknown; no save was replayed.");
                const { reconcileInterruptedApply } = await import("./agent/durable-checkpoints");
                const applyOutcome = await reconcileInterruptedApply(lateApplyCandidate, { revision: observed.revision, files: observed.project });
                if (applyOutcome === "conflict" || applyOutcome === "unknown") throw new Error("The authorized source read-back found a changed or incomplete source state. The candidate remains preserved; no save was replayed.");
                checkpointStatus = applyOutcome === "saved" ? "saved" : "proposal";
                dispositionAfterInitialize = checkpointStatus;
                durableSourceRevisionRef.current = observed.revision;
                recoveredSavedReadback = { revision: observed.revision, project: observed.project };
                base = { files: { ...observed.project.files }, encodings: observed.project.encodings };
                committedScratch = { ...base.files };
                committedEncodings = base.encodings ?? {};
                pendingScratch = { ...committedScratch };
                pendingEncodings = committedEncodings;
                lease = await durableStorage.readDurableLease(projectId, conversationId, ownerSession.ownerId);
              }
              if (lease.unresolvedEffects) throw new Error("An admitted or ambiguous write needs read-back and reconciliation before this project can continue.");
              const storage = await openDurableStorage({
                projectId, conversationId, ownerId: ownerSession.ownerId, executorId,
                nativeSnapshot: inspectedNativeSnapshot,
                onLeaseLost: (error) => {
                  leaseLost = true;
                  setOperationError(`Shared execution is stopping. ${error instanceof Error ? error.message : String(error)}`);
                  agentRef.current?.interrupt();
                },
                onAcknowledged(sequence) { acknowledgedSequence = sequence; },
                checkpoint: async (writes, sequence) => {
                  const currentRevision = await sources.inspectRevision(projectId);
                  if (currentRevision !== (durableSourceRevisionRef.current ?? savedRevision)) throw new Error("Saved sources changed during this conversation. Start a linked attempt from the current revision before continuing.");
                  if (writes.some((write: any) => write.type === "entry" && write.value?.kind === ToolResultEntry.kind)) {
                    committedScratch = { ...pendingScratch };
                    committedEncodings = pendingEncodings;
                  }
                  const committedFiles = { files: committedScratch, encodings: committedEncodings };
                  const input = await createCheckpointDraft({
                    projectId, sourcesRevision: durableSourceRevisionRef.current ?? savedRevision,
                    base, scratch: committedFiles,
                    modelView: committedFiles, modelContext: { sequence }, nativeSequence: sequence,
                    validationSettings: { modules: selectedProject.modules ?? {} },
                    historicalGate, ...(candidateId ? { candidateId } : {}),
                    status: checkpointStatus, ...(parentCheckpointId ? { parentCheckpointId } : {}),
                    ...(parentConversationId ? { parentConversationId } : {}),
                    ...(restoreProvenance ? { restoreProvenance } : {}),
                  });
                  return input;
                },
              });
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
                pendingScratch = { ...files };
                pendingEncodings = encodings ?? {};
              },
              onValidation(result: import("./agent/contracts").ValidationResult) {
                historicalGate = result;
                checkpointStatus = result.ok ? "proposal" : "working";
                if (result.ok) candidateId ??= crypto.randomUUID();
              },
              onCheckpointStatus(status: import("./agent/durable-checkpoints").CheckpointStatus, files: Record<string, string>, saved?: { revision: number; project: MiniAppProject }, encodings?: MiniAppProject["encodings"]) {
                checkpointStatus = status;
                if (status === "saved" && saved) {
                  durableSourceRevisionRef.current = saved.revision;
                  base = { files: { ...saved.project.files }, encodings: saved.project.encodings };
                  committedScratch = { ...base.files };
                  committedEncodings = base.encodings ?? {};
                } else {
                  committedScratch = { ...files };
                  committedEncodings = encodings ?? {};
                }
                pendingScratch = { ...committedScratch };
                pendingEncodings = committedEncodings;
              },
              onSavedSourceReadback(revision: number, saved: MiniAppProject) {
                durableSourceRevisionRef.current = revision;
                base = { files: { ...saved.files }, encodings: saved.encodings };
                committedScratch = { ...pendingScratch };
                committedEncodings = pendingEncodings;
              },
            };
          }
          const options: KonaeAgentOptions & { isCurrent: () => boolean } = {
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
              const base = projectRef.current;
              const candidate = materializeScratchProject(base, { files, encodings });
              const { buildProjectInBrowser } = await import("./runtime/browser-build");
              const built = await buildProjectInBrowser(candidate);
              if (!built.serverArtifact) return { status: "accepted" as const, scratchRevision: "no-functions", buildFingerprint: "no-functions" };
              const scratch = await freezeEditorCandidate(candidate, { ownerId: ownerSession.ownerId, baseRevision: sources.revision(base.id) ?? 0, deploymentId: deploymentsRef.current[base.id]?.id });
              return checkFunctionCandidate((name, args, signal) => platformMcp.call(name, args, signal), base.id, scratch.candidateDigest, built.serverArtifact);
            },
            previewTest: async (files, test, signal, encodings) => {
              const { runPreviewTest } = await import("./agent/preview-test");
              const candidate = materializeScratchProject(projectRef.current, { files, encodings });
              const frozen = await freezeEditorCandidate(candidate, {
                ownerId: ownerSession.ownerId, baseRevision: sources.revision(candidate.id) ?? 0,
                deploymentId: deploymentsRef.current[candidate.id]?.id,
              });
              const report = await runPreviewTest(frozen.project, hostLifecycleRef.current!.lifecycle.appliedHost, test, signal);
              return { ...report, revision: frozen.candidateDigest };
            },
            releaseFacts: async () => {
              const current = projectRef.current;
              const deploymentId = deploymentsRef.current[current.id]?.id;
              const facts = await readReleaseFacts(current.id, deploymentId);
              const modules = deploymentId ? await readModuleStates(deploymentId) : current.modules;
              return { ...facts, visibility: current.manifest.visibility === "private" ? "private" : "public", modules };
            },
            platform: {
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
                setAppSettingsOpen(false);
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
                } catch (error) { return { status: "failed", error: error instanceof Error ? error.message : String(error) }; }
                if (!current()) return { status: "declined" };
                return new Promise<PublishOutcome>((resolve) => {
                  settleAgentPublish({ status: "declined" });
                  agentPublishRequest.current = { callId: callId ?? crypto.randomUUID(), shared: stagingRecovery, resolve };
                  resolvePlatformConfirmation.current?.(false);
                  resolvePlatformConfirmation.current = null;
                  setPlatformConfirmation(null);
                  showDeployDialog();
                });
              },
              onChanged: () => setDomainVersion((version) => version + 1),
            },
          };
          const handle = stagingRecovery
            ? createDurableKonaeAgent(selectedProject, selectedConfig, keyStore, { ...options, ...durableRecoveryOptions, isCurrent: current })
            : stagingDurable
            ? createDurableKonaeAgent(selectedProject, selectedConfig, keyStore, {
              isCurrent: current,
              liveDatabase: options.liveDatabase,
              previewErrors: options.previewErrors,
              sourceFiles: options.sourceFiles,
              functionPreparation: options.functionPreparation,
              previewTest: options.previewTest,
              managedBuild: options.managedBuild,
            })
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
          if (stagingRecovery && agentLoad.current === initialization) setOperationError(error instanceof Error ? error.message : String(error));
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

  const beginDurableContinue = (conversationId: string) => {
    if (!durableRecoveryStaging) return;
    if (!durableKeyReady) {
      setOperationError("Add a provider key saved in this browser before continuing. Reading shared history does not need a key.");
      setSettingsOpen(true);
      return;
    }
    void platformMcp.call<{ can?: Record<string, unknown> }>("session_inspect", {}).then((session) => {
      if (session.can?.read !== true) throw new Error("Current session_inspect.can.read permission is not granted. History remains readable; continuation did not start.");
      const updated = new URL(window.location.href);
      updated.searchParams.set("agent", "durable-recovery");
      updated.searchParams.set("conversation", conversationId);
      history.replaceState(null, "", updated);
      const executorKey = `konae:durable-executor:${ownerSession.ownerId}:${project.id}`;
      if (!localStorage.getItem(executorKey)) localStorage.setItem(executorKey, crypto.randomUUID());
      agentRef.current?.dispose();
      agentRef.current = null;
      agentLoad.current = null;
      setAgent(null);
      setThreadResetToken((token) => token + 1);
      setOperationError("");
      setDurableApplyBlocked(false);
      setPendingDurableContinue(conversationId);
    }).catch((error) => setOperationError(error instanceof Error ? error.message : String(error)));
  };

  const prepareDurableEffectRead = async (conversationId: string, effect: DurableEffectReceipt, sql: string | undefined, isCurrent: () => boolean) => {
    const current = () => isCurrent() && projectRef.current.id === project.id && ownerSessionRef.current.ownerId === ownerSession.ownerId;
    if (!current()) throw new Error("The selected owner, project or conversation changed. Choose the effect again before reading it.");
    if (effect.state !== "unknown") throw new Error("The effect is still running or has already been resolved. Refresh history before continuing.");
    const session = await platformMcp.call<{ can?: Record<string, unknown> }>("session_inspect", {});
    if (!current()) throw new Error("The selected owner, project or conversation changed. No read-back was sent.");
    if (session.can?.read !== true) throw new Error("Current session_inspect.can.read permission is not granted. No read-back was sent.");
    const guide = await platformMcp.call<{ readBack?: { map?: Record<string, unknown> } }>("platform_guide", { topic: "rules" });
    if (!current()) throw new Error("The selected owner, project or conversation changed. No read-back was sent.");
    const documentedRead = guide.readBack?.map?.[effect.tool];
    const expectedRead = documentedRead === "release_read" && !effect.intent?.planId ? "project_inspect" : documentedRead;
    if (typeof expectedRead !== "string") throw new Error("platform_guide rules does not document a read-back for this effect. Its outcome remains unresolved.");
    if (expectedRead === "project_sources_read") throw new Error("Source Apply keeps its existing source-based reconciliation flow. Use Check saved source outcome for that effect.");
    const supported = new Set(["app_invitations_list", "database_execute", "project_inspect", "release_read", "modules_read", "path_read", "domain_read"]);
    if (!supported.has(expectedRead)) throw new Error(`The documented ${expectedRead} read-back is not available in this owner action. Its outcome remains unresolved.`);
    if (expectedRead === "app_invitations_list" && session.can?.manage_users !== true) throw new Error("Current session_inspect.can.manage_users permission is not granted for app_invitations_list. No read-back was sent.");
    let args: Record<string, unknown>;
    if (expectedRead === "database_execute") {
      if (session.can?.write !== true) throw new Error("Current session_inspect.can.write permission is not granted for database_execute SQL. No read-back was sent.");
      const { isBoundedReadOnlySelect } = await import("./agent/platform-tools");
      if (!current()) throw new Error("The selected owner, project or conversation changed. No read-back was sent.");
      if (typeof sql !== "string" || !isBoundedReadOnlySelect(sql)) throw new Error("Enter one read-only SELECT with a numeric LIMIT from 1 to 1000 that inspects the affected rows.");
      args = { projectId: project.id, operation: "sql", input: { sql } };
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
    const current = () => isCurrent() && projectRef.current.id === project.id && ownerSessionRef.current.ownerId === ownerSession.ownerId;
    if (!current()) throw new Error("The selected owner, project or conversation changed. No observation was recorded.");
    if (effect.state !== "unknown") throw new Error("The receipt is no longer awaiting observation. Refresh history before confirming.");
    const session = await platformMcp.call<{ can?: Record<string, unknown> }>("session_inspect", {});
    if (!current()) throw new Error("The selected owner, project or conversation changed. No observation was recorded.");
    if (session.can?.read !== true) throw new Error("Current session_inspect.can.read permission is not granted. No observation was recorded.");
    if (read.tool === "database_execute" && session.can?.write !== true) throw new Error("Current session_inspect.can.write permission is not granted for database_execute SQL. No observation was recorded.");
    const guide = await platformMcp.call<{ readBack?: { map?: Record<string, unknown> } }>("platform_guide", { topic: "rules" });
    if (!current()) throw new Error("The selected owner, project or conversation changed. No observation was recorded.");
    const documentedRead = guide.readBack?.map?.[effect.tool];
    const expectedRead = documentedRead === "release_read" && !effect.intent?.planId ? "project_inspect" : documentedRead;
    if (expectedRead !== read.tool) throw new Error("platform_guide rules changed. Refresh the evidence before confirming this observation.");
    if (read.tool === "app_invitations_list" && session.can?.manage_users !== true) throw new Error("Current session_inspect.can.manage_users permission is not granted. No observation was recorded.");
    const expectedProjectId = project.id;
    if (read.args.projectId !== expectedProjectId) throw new Error("The read-back arguments no longer target the open project.");
    const result = await platformMcp.callForAgent(read.tool, read.args, {
      projectId: project.id,
      conversationId,
      executorId: effect.executorId,
      generation: effect.generation,
      callId: crypto.randomUUID(),
      observesCallId: effect.callId,
    });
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
    const follow = () => { invalidateProjectSelection(); setRoute(parseRoute(window.location.pathname)); };
    window.addEventListener("popstate", follow);
    return () => window.removeEventListener("popstate", follow);
  }, []);

  useEffect(() => () => {
    retryLoadController.current?.abort();
    projectSelectionVersion.current++;
  }, []);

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
    let active = true;
    if (sources.hasSources(target.id) && !sources.isLoaded(target.id)) {
      setLoadingProjectId(target.id);
      setProjectLoadError("");
      const controller = new AbortController();
      void sources.loadProject(target.id, controller.signal).then((loadedProject) => {
        if (active && loadedProject) acceptProjectSelection(loadedProject, selectionVersion, true);
        else if (active && isCurrentProjectSelection(target.id, selectionVersion)) setProjectLoadError("This project no longer has saved sources.");
      }).catch((error) => { if (active && isCurrentProjectSelection(target.id, selectionVersion)) setProjectLoadError(error instanceof Error ? error.message : String(error)); });
      return () => { active = false; controller.abort(); };
    }
    acceptProjectSelection(target, selectionVersion);
    return () => { active = false; };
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
    const target = arrival.current;
    arrival.current = "preview";
    setStage("preview");
    setCompactPanel("preview");
    show(target);
    if (compact && target === "agent") requestAnimationFrame(() => requestAnimationFrame(() => document.getElementById("agent-start")?.focus()));
  }, [route]);

  const startLinkedRecoveryAttempt = async () => {
    const review = staleRecoveryReview;
    if (!review || !review.checkpointId || !durableRecoveryStaging) return;
    try {
      const observed = await sources.observeSaved(project.id);
      if (!observed.project) throw new Error("Current saved sources could not be read for the linked attempt.");
      const { createDurableConversation } = await import("./agent/durable-storage");
      sources.markPublished(project.id, observed.revision, observed.project);
      projectRef.current = observed.project;
      setProject(observed.project);
      const created = await createDurableConversation(project.id, ownerSession.ownerId);
      stagedParentCheckpointRef.current = review.checkpointId;
      const key = `konae:durable-recovery:${ownerSession.ownerId}:${project.id}`;
      localStorage.setItem(key, created.id);
      const updated = new URL(window.location.href);
      updated.searchParams.set("conversation", created.id);
      history.replaceState(null, "", updated);
      agentRef.current?.dispose();
      agentRef.current = null;
      agentLoad.current = null;
      setAgent(null);
      setThreadResetToken((token) => token + 1);
      setOperationError("");
      const handle = await ensureAgent();
      if (!handle) throw new Error("The linked attempt could not be initialized.");
      setStaleRecoveryReview(null);
      setDurableApplyBlocked(false);
    } catch (error) {
      setOperationError(error instanceof Error ? error.message : String(error));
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
      sources.markPublished(expectedProjectId, rechecked.revision, rechecked.project);
      projectRef.current = rechecked.project;
      setProject(rechecked.project);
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
        provenance: { parentConversationId, parentCheckpointId: checkpointId, parentSequence: sequence },
      };
      const key = `konae:durable-recovery:${expectedOwnerId}:${expectedProjectId}`;
      localStorage.setItem(key, created.id);
      const updated = new URL(window.location.href);
      updated.searchParams.set("conversation", created.id);
      history.replaceState(null, "", updated);
      setDurableHistoryOpen(false);
      agentRef.current?.dispose(); agentRef.current = null; agentLoad.current = null; setAgent(null); setThreadResetToken((token) => token + 1);
      if (!selectionIsCurrent()) throw new Error("The owner or project changed before the restored branch could be activated.");
      const handle = await ensureAgent();
      if (!handle) throw new Error("The restored proposal branch could not be initialized.");
      if (!selectionIsCurrent()) throw new Error("The owner or project changed while opening the restored branch.");
      setRestoredProposalReview({ sourceRevision: rechecked.revision, files: stagedCheckpointDiff({ files: rechecked.project.files, encodings: rechecked.project.encodings }, recovered.scratch), provenance: { parentConversationId, parentCheckpointId: checkpointId, parentSequence: sequence } });
      setOperationError(`Restored as a new proposal from checkpoint ${checkpointId}. Its files are compared with current saved revision ${rechecked.revision}; only candidate files changed. External outcomes and records remain in the parent conversation.`);
    } catch (error) {
      if (createdConversationId) {
        try {
          const { readDurableConversation, deleteDurableConversation } = await import("./agent/durable-storage");
          const created = await readDurableConversation(expectedProjectId, createdConversationId, expectedOwnerId);
          if (created.lastSeq === 0) await deleteDurableConversation(expectedProjectId, createdConversationId, expectedOwnerId);
        } catch {}
      }
      setOperationError(error instanceof Error ? error.message : String(error));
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
    } catch (error) { setOperationError(error instanceof Error ? error.message : String(error)); }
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
        const message = `Apply was not sent because its checkpoint was not acknowledged. The saved sources are unchanged. ${error instanceof Error ? error.message : String(error)}`;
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
        observed?.project ? { revision: observed.revision, files: observed.project } : null,
      );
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
          setStaleRecoveryReview({ checkpointId, reason, files: stagedCheckpointDiff({ files: project.files, encodings: project.encodings }, { files: next.files, encodings: next.encodings }) });
          setDurableApplyBlocked(true);
          sources.markPublished(project.id, observed.revision, observed.project);
          projectRef.current = observed.project;
          setProject(observed.project);
          setPreviewProject(observed.project);
          const observedSnapshot = JSON.stringify(observed.project);
          synchronized.current.set(project.id, observedSnapshot);
          serverSnapshots.current.set(project.id, observedSnapshot);
          setOperationError(reason);
          message = reason;
        } else if (reconciled === "unknown" || dispositionError) {
          setDurableApplyBlocked(true);
          message = `Apply outcome is unobserved. Do not retry until current saved sources have been read back and the conversation checkpoint is reconciled. ${saveError instanceof Error ? saveError.message : saveError ? String(saveError) : ""}${dispositionError instanceof Error ? ` ${dispositionError.message}` : ""}`;
          setOperationError(message);
        } else {
          setDurableApplyBlocked(false);
          message = `Apply was not saved; read-back confirms the base revision is still current, so the proposal remains ready for review. ${saveError instanceof Error ? saveError.message : saveError ? String(saveError) : ""}`;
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
      catch (error) { setOperationError(`Saved sources were read back at revision ${observed.revision}, but the saved lifecycle checkpoint did not receive acknowledgement. Recovery will reconcile it on reopen. ${error instanceof Error ? error.message : String(error)}`); }
      const snapshot = JSON.stringify(next);
      synchronized.current.set(project.id, snapshot);
      serverSnapshots.current.set(project.id, snapshot);
    }
    const hostApplied = await hostLifecycle.applyProposal(approvedPreview.id, {
      schema: next.files["schema.sql"],
      actions: next.files["actions.json"],
      search: previewSearchSource(next),
      fileAccess: next.modules?.files?.fileAccess as "app-users" | undefined,
    });
    if (!hostApplied) return false;
    setProposalPreview(null);
    setProposalPreparation(null);
    setProject(next);
    setPreviewProject(approvedPreview.project);
    agentRef.current?.reseed(next.files, next.encodings);
    if (applied.changedFiles[0] && isEditorFile(applied.changedFiles[0])) {
      setActiveFile(applied.changedFiles[0]);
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
    onApply: applyAgentProposal,
    onDiscard: async () => {
      const proposal = agentRef.current?.proposal();
      try {
        if (proposal && agentRef.current?.recordDisposition) await agentRef.current.recordDisposition("discarded", proposal.files);
        else agentRef.current?.discard();
      } catch (error) {
        const message = `Discard could not be saved to conversation history. The proposal and Preview remain available. ${error instanceof Error ? error.message : String(error)}`;
        setOperationError(message);
        throw new Error(message);
      }
      await hostLifecycle.discardProposal(proposalPreview?.id);
      setProposalPreview(null);
      setProposalPreparation(null);
    },
    providers: PROVIDERS,
    draftKey: project.id,
    draftStorage: workspaceStorage,
  });

  useEffect(() => {
    const proposal = agentThread.state.proposal;
    if (staleRecoveryReview) {
      void hostLifecycle.discardProposal(proposalPreview?.id);
      setProposalPreview(null);
      setProposalPreparation(null);
      return;
    }
    if (agentThread.footer.kind !== "validated" || !proposal) {
      void hostLifecycle.discardProposal(proposalPreview?.id);
      setProposalPreview(null);
      setProposalPreparation(null);
      return;
    }
    if (proposalPreview?.proposal === proposal && hostLifecycle.isProposalReady(proposalPreview.id)) return;
    const candidate = proposalPreviewProject(project, proposal);
    if (!candidate) {
      void hostLifecycle.discardProposal(proposalPreview?.id);
      setProposalPreview(null);
      setProposalPreparation(null);
      return;
    }
    let current = true;
    setProposalPreview(null);
    setProposalPreparation({ proposal });
    setOperationError("");
    const id = `proposal:${project.id}:${crypto.randomUUID()}`;
    const recoveredCandidate = recoveredProposalRef.current;
    void (async () => {
      try {
        const compiled = await compileProjectInBrowser(candidate);
        if (!current) return;
        const prepareHost = recoveredCandidate ? hostLifecycle.prepareRecoveredProposal.bind(hostLifecycle) : hostLifecycle.prepareProposal.bind(hostLifecycle);
        const host = await prepareHost(id, {
          schema: candidate.files["schema.sql"],
          actions: candidate.files["actions.json"],
          search: previewSearchSource(candidate),
          fileAccess: candidate.modules?.files?.fileAccess as "app-users" | undefined,
        });
        if (!host || !current) {
          await hostLifecycle.discardProposal(id);
          return;
        }
        setProposalPreview({
          id,
          proposal,
          project: {
            ...candidate,
            files: { ...candidate.files, "index.html": compiled.body, "styles.css": compiled.styles, "app.js": compiled.script },
          },
        });
        setProposalPreparation(null);
        if (recoveredCandidate) {
          recoveredProposalRef.current = false;
          setOperationError(RECOVERED_PREVIEW_RESET_NOTICE);
        }
        setStage("preview");
      } catch (error) {
        if (current) setProposalPreparation({ proposal, error: error instanceof Error ? error.message : String(error) });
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
    && hostLifecycle.isProposalReady(proposalPreview.id)
    ? proposalPreview
    : null;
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
    setPreviewProject(fresh);
    setThreadResetToken((token) => token + 1);
    setActiveFile("app.js");
    setSelectedPath("app.js");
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
      setOperationError(`Export failed: ${error instanceof Error ? error.message : String(error)}`);
    } finally {
      setExporting(false);
    }
  };

  const exportDatabase = async () => {
    const bytes = databaseTarget === "deployed" && deployedDatabase
      ? await deployedDatabase.exportDatabase()
      : await hostRef.current.exportDatabase();
    const suffix = databaseTarget === "deployed" ? ".deployed" : "";
    downloadBlob(new Blob([bytes as BlobPart], { type: "application/vnd.sqlite3" }), `${project.slug}${suffix}.sqlite`);
  };

  function settleAgentPublish(outcome: PublishOutcome, request = agentPublishRequest.current) {
    if (!request || agentPublishRequest.current !== request) return;
    agentPublishRequest.current = null;
    request.resolve(outcome);
  }

  function showDeployDialog() {
    const pending = pendingPublications.current.get(project.id);
    setDeployment(pending?.observed ? pending.receipt : null);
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
    const detail = error instanceof Error ? error.message : String(error);
    pending.message = pending.observed && pending.receipt
      ? `Deployment ${pending.receipt.url} was confirmed and read back. Do not repeat release. The project source baseline still needs reconciliation: ${detail}`
      : detail;
    pendingPublications.current.set(projectId, pending);
    if (projectRef.current.id === projectId) {
      setDeployError(pending.message);
      setOperationError(pending.message);
    }
    return pending.message;
  }

  const deploy = async (visibility: DeploymentVisibility, signupMode?: SignupMode) => {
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
        upload: platformMcp.upload.bind(platformMcp),
        cancel: platformMcp.cancel.bind(platformMcp),
      } : undefined;
      let plan: ReleasePlan;
      let receipt: DeploymentReceipt | null;
      let confirmedSourcesRevision: number | null = null;
      try {
        let published;
        if (reviewed) {
          published = await publishReviewedProject(fencedClient ?? platformMcp, {
            projectId: project.id, review: reviewed, readCurrent: () => managedBuild.readCurrent(project), confirm: confirmSchema,
          });
        } else {
          const deployment = deploymentsRef.current[project.id];
          const buildProject = deployment
            ? { ...project, modules: await readModuleStates(deployment.id) }
            : project;
          const artifact = await buildProjectInBrowser(buildProject);
          const initialSignupPolicy = !activeDeployment && signupMode ? { mode: signupMode, allowlist: [] } : undefined;
          published = await deployProject(project, visibility, artifact, confirmSchema, initialSignupPolicy, observedSourcesRevision, deploymentsRef.current[project.id] ? undefined : project.modules, fencedClient);
        }
        plan = published.plan;
        receipt = published.receipt;
        confirmedSourcesRevision = published.sourcesRevision;
      } catch (error) {
        if (!(error instanceof ReleaseOutcomeUnknown)) throw error;
        plan = error.plan;
        receipt = null;
      }
      const sameSharedBase = () => sharedAgent !== null && agentRef.current === sharedAgent
        && projectRef.current.id === project.id && sharedBaseRevision === observedSourcesRevision
        && durableSourceRevisionRef.current === sharedBaseRevision;
      const reconcileSharedSources = agentPublish || sameSharedBase();
      const readback: PublicationReadback = {
        receipt,
        observed: confirmedSourcesRevision !== null,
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
              ? await readReviewedRelease(client, plan)
              : await readRelease<DeploymentReceipt>(client, plan);
            if (!observed) throw new ReleaseOutcomeUnknown(plan, "Konae has no confirmed receipt for this plan yet.");
            if (readback.receipt && !matchesDeploymentReceipt(readback.receipt, observed.receipt)) {
              throw new Error("Published deployment did not match the release receipt.");
            }
            readback.receipt = observed.receipt;
            confirmedSourcesRevision = observed.sourcesRevision;
            readback.observed = true;
          }
          const record = readback.receipt;
          if (!record || confirmedSourcesRevision === null) throw new Error("The confirmed release receipt is missing.");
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
            if (projectRef.current.id === project.id) setSourceConflict(true);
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
          const releasedSnapshot = JSON.stringify(releasedProject);
          sources.markPublished(project.id, confirmedSourcesRevision, releasedProject);
          serverSnapshots.current.set(project.id, releasedSnapshot);
          synchronized.current.set(project.id, releasedSnapshot);
          const original = JSON.stringify(project);
          setProject((current) => current.id === project.id && JSON.stringify(current) === original ? releasedProject : current);
          setProjects((current) => current.map((item) => item.id === project.id && JSON.stringify(item) === original ? releasedProject : item));
          if (projectRef.current.id === project.id) setExportAhead(false);
          pendingPublications.current.delete(project.id);
        },
      };
      publication = readback;
      await readback.readBack(true);
      const record = readback.receipt;
      if (!record) throw new Error("The confirmed release receipt is missing.");
      settleAgentPublish({ status: "published", url: record.url, visibility: record.manifest.visibility }, request);
    } catch (error) {
      if (error instanceof SchemaChangeDeclined) return;
      if (isSignedOutError(error)) refreshOwnerSession();
      const detail = error instanceof Error ? error.message : String(error);
      setDeployError(detail);
      setDeployErrorCode(error instanceof McpError ? error.refusal?.code : undefined);
      if (publication) {
        const message = recordPublicationReadbackFailure(project.id, publication, error);
        const record = publication.observed ? publication.receipt : null;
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
    void sources.loadProject(projectId, controller.signal).then((loadedProject) => {
      if (!isCurrentProjectSelection(projectId, selectionVersion)) return;
      if (loadedProject) acceptProjectSelection(loadedProject, selectionVersion, true);
      else setProjectLoadError("This project no longer has saved sources.");
    }).catch((error) => {
      if (!controller.signal.aborted && isCurrentProjectSelection(projectId, selectionVersion)) {
        setProjectLoadError(error instanceof Error ? error.message : String(error));
      }
    }).finally(() => {
      if (retryLoadController.current === controller) retryLoadController.current = null;
    });
  };

  const openProject = (projectId: string, entry: "preview" | "agent" | "code" = "preview") => {
    const next = projects.find((item) => item.id === projectId);
    if (!next) { if (missing.some((item) => item.id === projectId)) openEditorRoute(projectId); return; }
    arrival.current = entry === "code" ? "code" : entry === "agent" ? "agent" : "preview";
    if (!sources.hasSources(projectId) || sources.isLoaded(projectId)) {
      setProject(next);
      setThreadResetToken((token) => token + 1);
      setActiveFile(entry === "code" ? "app.js" : "index.html");
      setSelectedPath(entry === "code" ? "app.js" : "index.html");
      setDatabaseTarget(null);
    }
    openEditorRoute(next.id);
  };

  const createProject = async (name: string, template: TemplateId | "scratch" = defaultTemplate, description?: string) => {
    const selection = projectSelectionVersion.current;
    try {
      const { project: next, entry } = await createSavedProject(workspaceStorage, sources, projects, name, template, description);
      onWorkspaceNotice("");
      const snapshot = JSON.stringify(next);
      serverSnapshots.current.set(next.id, snapshot);
      synchronized.current.set(next.id, snapshot);
      setProjects((current) => [...current, next]);
      if (projectSelectionVersion.current !== selection || routeRef.current.screen !== "projects") return;
      arrival.current = entry;
      setProject(next);
      setPreviewProject(next);
      setThreadResetToken((token) => token + 1);
      setActiveFile("app.js");
      setSelectedPath("app.js");
      setDatabaseTarget(null);
      openEditorRoute(next.id);
    } catch (cause) {
      onWorkspaceNotice(cause instanceof Error ? cause.message : String(cause));
    }
  };

  const deleteMissingProject = async (item: ProjectMetadata, name: string) => {
    await sources.deleteProject(item.id, name);
    setMissing((current) => current.filter((entry) => entry.id !== item.id));
    setDeployments((current) => {
      const { [item.id]: _removed, ...rest } = current;
      return rest;
    });
  };

  const deleteEditableProject = async (item: ProjectMetadata, name: string) => {
    await sources.deleteProject(item.id, name);
    synchronized.current.delete(item.id);
    setProjects((current) => current.filter((entry) => entry.id !== item.id));
    setDeployments((current) => {
      const { [item.id]: _removed, ...rest } = current;
      return rest;
    });
  };

  const setActionAccess = (name: string, access: RuntimeActionAccess) => {
    let parsed: { actions?: Record<string, { access?: string }> };
    try {
      parsed = JSON.parse(project.files["actions.json"] ?? emptyActionProgram);
    } catch {
      setOperationError("actions.json is not valid JSON, so who can run it cannot be changed from here.");
      return;
    }
    if (!parsed.actions?.[name]) return;
    parsed.actions[name].access = access;
    const source = JSON.stringify(parsed, null, 2);
    let program;
    try {
      program = parseServerActionSource(source);
    } catch (error) {
      setOperationError(error instanceof Error ? error.message : String(error));
      return;
    }
    const next = {
      ...project,
      files: { ...project.files, "actions.json": source },
      updatedAt: Date.now(),
    };
    setProject(next);
    setPreviewProject(next);
  };

  const setVisibility = (visibility: "public" | "private") => {
    const next = { ...project, manifest: { ...project.manifest, visibility }, updatedAt: Date.now() };
    setProject(next);
    setPreviewProject(next);
  };

  if (route.screen === "not-found") return <NotFound what={route.what} path={route.path} />;

  if (screen === "projects") {
    return <><ProjectDashboard projects={projects} deployments={deployments} ownerSession={ownerSession} missing={missing} notice={workspaceNotice} onDeleteMissing={deleteMissingProject} onDeleteProject={deleteEditableProject} onOpenProject={openProject} onCreateProject={createProject} modelConnected={agentThread.live} returnFocusTo={leftProject.current} />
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

  const actionsRefusal = actionReadout(project.files["actions.json"] ?? emptyActionProgram, project.manifest.visibility).refusal;
  const quietDeploy = asCreated && agentThread.draft.trim() !== "";
  const sections: { id: PanelId; label: string; icon: typeof Code2 }[] = [
    { id: "preview", label: "Preview", icon: Play },
    { id: "agent", label: "Describe", icon: Sparkles },
    { id: "code", label: "Files", icon: Code2 },
    { id: "data", label: "Data", icon: Database },
    { id: "auth", label: "Access", icon: UserRound },
    { id: "files", label: "Uploads", icon: FolderOpen },
    { id: "activity", label: "What happened", icon: Activity },
  ];
  const navItems: TabBarItem<PanelId>[] = sections
    .filter((section) => !(section.id === "agent" && wide))
    .map((section) => {
      const Icon = section.icon;
      return {
        id: section.id,
        label: section.label,
        icon: <Icon size={14} aria-hidden="true" />,
        tabId: `section-${section.id}`,
        badge: section.id === "code" && actionsRefusal ? "refused" : undefined,
      };
    });
  const usageHref = activeDeployment ? `/usage?deployment=${encodeURIComponent(activeDeployment.id)}` : "/usage";

  const reveal = show;

  const openRefusal = () => {
    const source = projectRef.current.files["actions.json"] ?? emptyActionProgram;
    const spot = refusedSpot(source, actionReadout(source, projectRef.current.manifest.visibility).refusal);
    setActiveFile("actions.json");
    setSelectedPath("actions.json");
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
      setExplorerOpen(false);
      return;
    }
    setExplorerOpen(true);
    if (!filesShowing) reveal("code");
    if (focus) requestAnimationFrame(() => document.getElementById("explorer-new-file")?.focus());
  };

  const runtimeProblems = previewProblems.filter((problem) => problem.kind === "error" || problem.kind === "unhandledrejection").length;
  const schemaProblem = previewProblems.find((problem) => problem.kind === "schema");

  const indentWithTab = (event: ReactKeyboardEvent<HTMLTextAreaElement>) => {
    if (event.key === "Escape") {
      codeTabEscape.current = true;
      return;
    }
    if (event.key !== "Tab" || event.metaKey || event.ctrlKey || event.altKey) {
      codeTabEscape.current = false;
      return;
    }
    if (codeTabEscape.current) {
      codeTabEscape.current = false;
      return;
    }
    event.preventDefault();
    const element = event.currentTarget;
    const { selectionStart: start, selectionEnd: end, value } = element;
    let next: string;
    let caret: [number, number];
    if (event.shiftKey) {
      const lineStart = value.lastIndexOf("\n", start - 1) + 1;
      const removed = value.startsWith("  ", lineStart) ? 2 : value.startsWith(" ", lineStart) ? 1 : 0;
      if (!removed) return;
      next = value.slice(0, lineStart) + value.slice(lineStart + removed);
      caret = [Math.max(lineStart, start - removed), Math.max(lineStart, end - removed)];
    } else {
      next = `${value.slice(0, start)}  ${value.slice(end)}`;
      caret = [start + 2, start + 2];
    }
    updateFile(next);
    requestAnimationFrame(() => editorRef.current?.setSelectionRange(...caret));
  };

  const fileLead = ["actions.json", "schema.sql", "index.html", "styles.css", "app.js"];
  const explorerFiles = [...new Set([...Object.keys(project.files), ACTION_CONTRACT_MARKDOWN])].sort((a, b) => {
    const ai = fileLead.indexOf(a);
    const bi = fileLead.indexOf(b);
    return (ai === -1 ? 99 : ai) - (bi === -1 ? 99 : bi) || a.localeCompare(b);
  });
  const canEditSelection = Boolean(selectedPath) && !protectedProjectPaths.has(selectedPath) && selectedPath !== ACTION_CONTRACT_MARKDOWN;

  const explorerNav = (
    <nav className="explorer-panel" id="file-list" aria-label="Project files">
      <div className="explorer-heading">
        <button id="explorer-new-file" aria-label="New file" title="New file" onClick={() => startNewEntry("file")}><FilePlus2 size={12} /></button>
        <button aria-label="New folder" title="New folder" onClick={() => startNewEntry("folder")}><FolderPlus size={12} /></button>
        <button aria-label="Rename selected path" title="Rename selected path" disabled={!canEditSelection} onClick={startRename}><Pencil size={12} /></button>
        <button aria-label="Delete selected path" title="Delete selected path" disabled={!canEditSelection} onClick={() => setPendingDelete(selectedPath)}><Trash2 size={12} /></button>
      </div>
      {newEntry && <div className="explorer-create">
        <label htmlFor="new-project-path">{newEntry === "file" ? "File path" : "Folder path"}</label>
        <input id="new-project-path" autoFocus value={newEntryPath} aria-invalid={treeError ? true : undefined} aria-describedby={treeError ? "tree-error" : undefined} placeholder={newEntry === "file" ? "src/features/tasks.ts" : "src/features"} onChange={(event) => { setNewEntryPath(event.target.value); setTreeError(""); }} onKeyDown={(event) => { if (event.key === "Enter") addTreeEntry(); if (event.key === "Escape") setNewEntry(null); }} />
        <button onClick={addTreeEntry}>Create</button>
        <button onClick={() => setNewEntry(null)}>Cancel</button>
        {treeError && <span id="tree-error" role="alert">{treeError}</span>}
      </div>}
      {renaming && <div className="explorer-create">
        <label htmlFor="rename-project-path">New path for {selectedPath}</label>
        <input id="rename-project-path" autoFocus value={renameValue} aria-invalid={treeError ? true : undefined} aria-describedby={treeError ? "tree-error" : undefined} onChange={(event) => { setRenameValue(event.target.value); setTreeError(""); }} onKeyDown={(event) => { if (event.key === "Enter") renameSelectedPath(); if (event.key === "Escape") setRenaming(false); }} />
        <button onClick={renameSelectedPath}>Rename</button>
        <button onClick={() => setRenaming(false)}>Cancel</button>
        {treeError && <span id="tree-error" role="alert">{treeError}</span>}
      </div>}
      <ExplorerTree
        files={explorerFiles}
        directories={project.directories}
        activeFile={activeFile}
        selectedPath={selectedPath}
        iconFor={(path) => fileMetaFor(path).icon}
        noteFor={(path) => path === "actions.json" ? "who may read and write" : path === "schema.sql" ? "the tables" : path === ACTION_CONTRACT_MARKDOWN ? "generated" : ""}
        onSelect={setSelectedPath}
        onOpenFile={(file) => { setActiveFile(file); setSelectedPath(file); }}
      />
    </nav>
  );

  const codePanel: PanelRender = {
    id: "code",
    title: activeMeta.label,
    icon: <Code2 size={11} />,
    actions: (
      <>
        <select className={`file-switch ${compact && explorerFiles.length > 4 ? "is-overflow" : ""}`} aria-label="Open file" value={activeFile} onChange={(event) => { setActiveFile(event.target.value); setSelectedPath(event.target.value); }}>
          {explorerFiles.map((file) => <option key={file} value={file}>{file}</option>)}
        </select>
        <span className="panel-meta">{activeFile === "actions.json" ? `${listedActions(activeSource)} action${listedActions(activeSource) === 1 ? "" : "s"}` : activeEncoded ? formatBytes(sourceBytes(project, activeFile).length) : `${activeMeta.language} · ${lines} lines`}</span>
        <button
          className={`file-list-toggle ${explorerOpen ? "is-open" : ""}`}
          aria-expanded={explorerOpen}
          aria-controls={explorerOpen ? "file-list" : undefined}
          title="Show the project's files, with New file and New folder (Ctrl+B or Cmd+B)"
          onClick={() => toggleExplorer()}
        >
          <FolderTree size={11} /> File list
        </button>
        <button className="active" onClick={() => runPreview({ show: true })}><Play size={11} fill="currentColor" /> {activeFile === "schema.sql" || activeFile === "actions.json" ? "Check" : "Run"}</button>
      </>
    ),
    body: (
      <div className={`code-workspace ${explorerOpen ? "has-file-list" : ""}`}>
        {explorerOpen && explorerNav}
        <div className="code-panel">
          {compact && explorerFiles.length > 4 && (
            <ul className="compact-file-list" aria-label="Project files">
              {explorerFiles.map((file) => (
                <li key={file}>
                  <button
                    type="button"
                    className={file === activeFile ? "active" : undefined}
                    aria-current={file === activeFile ? "page" : undefined}
                    onClick={() => { setActiveFile(file); setSelectedPath(file); }}
                  >
                    {file}
                  </button>
                </li>
              ))}
            </ul>
          )}
          {activeFile === "actions.json" && <ActionReadout source={activeSource} visibility={project.manifest.visibility} onJump={openRefusal} />}
          {activeFile !== "actions.json" && actionsRefusal && <Alert tone="danger" className="code-refusal" title="actions.json is refused" action={<Button size="sm" onClick={openRefusal}>{refusedLabel(project.files["actions.json"] ?? "", actionsRefusal)}</Button>}>{actionsRefusal}</Alert>}
          {contractOpen ? <ActionContractView state={actionContract} /> : activeEncoded ? <Alert className="code-not-text" title={`${activeFile} is not text`}>The editor saves its {formatBytes(sourceBytes(project, activeFile).length)} with the app as they are, and cannot change them. To replace it, export the app, put the new file in the folder's app/, and import the folder with Sources only, in App settings under Import.</Alert> : <div className="code-area">
            <div className="line-numbers" aria-hidden="true" ref={gutterRef}>
              {Array.from({ length: lines }, (_, index) => <span key={index}>{index + 1}</span>)}
            </div>
            <textarea
              ref={editorRef}
              value={activeSource}
              onChange={(event) => updateFile(event.target.value)}
              onKeyDown={indentWithTab}
              aria-describedby="code-editor-keys"
              onScroll={(event) => {
                if (gutterRef.current) gutterRef.current.scrollTop = event.currentTarget.scrollTop;
              }}
              spellCheck={false}
              aria-label={`${activeFile} code editor`}
            />
          </div>}
          <p id="code-editor-keys" className="editor-keys">Tab inserts two spaces. Press Escape, then Tab, to leave the editor.</p>
          {(runtimeProblems > 0 || schemaProblem) && (
            <footer className="editor-status">
              <span className={schemaProblem ? "is-failing" : ""} title={schemaProblem?.message}>
                <Wifi size={12} /> {schemaProblem ? "schema.sql failed" : `${runtimeProblems} preview error${runtimeProblems === 1 ? "" : "s"}`}
              </span>
            </footer>
          )}
        </div>
      </div>
    ),
  };

  const capabilityPanel = (id: "data" | "files" | "auth", label: string, icon: ReactNode): PanelRender => ({
    id,
    title: label,
    icon,
    body: visited.has(id) && (
        <CapabilityWorkspace
          fallback={<LoadingBlock label="Loading this panel" rows={4} className="panel-loading" />}
          view={id === "data" ? "database" : id}
          host={hostRef.current}
          onEditSchema={() => { setActiveFile("schema.sql"); reveal("code"); }}
          onExportDatabase={() => void exportDatabase()}
          onFilesChanged={() => runPreview()}
          deployedDatabase={deployedDatabase}
          databaseTarget={databaseTarget}
          deployedLabel={activeDeployment?.url.replace(/^https?:\/\//, "")}
          onDatabaseTargetChange={setDatabaseTarget}
          actionsSource={project.files["actions.json"]}
          onSetAccess={setActionAccess}
          visibility={project.manifest.visibility}
          onSetVisibility={setVisibility}
          projectId={project.id}
          deployment={activeDeployment ? { id: activeDeployment.id, url: activeDeployment.url } : undefined}
          authView={authView}
          onAuthViewChange={setAuthView}
          inviteFocus={inviteFocus}
          accessUndeployed={accessNotDeployed(project, activeDeployment)}
          onDeploy={showDeployDialog}
        />
    ),
  });

  const activityPanel: PanelRender = {
    id: "activity",
    title: "What happened",
    icon: <Activity size={11} />,
    body: visited.has("activity") && (
        <WhatHappenedView
          fallback={<LoadingBlock label="Loading this panel" rows={4} className="panel-loading" />}
          deployment={activeDeployment ? { id: activeDeployment.id, url: activeDeployment.url } : undefined}
          onOpen={(place) => {
            if (place === "capsule") { setActiveFile("actions.json"); reveal("code"); return; }
            setAuthView(place);
            reveal("auth");
          }}
        />
    ),
  };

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
        <p className="preview-caption">
          {activeDeployment
            ? <>This preview uses test rows. The live app has {liveRows === null ? "its own rows" : `${liveRows} row${liveRows === 1 ? "" : "s"}`}. <button type="button" className="link-button" onClick={() => { setDatabaseTarget("deployed"); show("data"); }}>See live rows</button></>
            : <>This preview uses test rows. Deploy to give the app its own address and rows.</>}
        </p>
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
        <div className={`preview-canvas ${viewport}`}>
          {activePreviewProject
            ? <iframe key={`${activePreviewId}:${previewEpoch}:${previewDocumentKey}`} ref={setPreviewFrame} title="Mini-app preview" sandbox="allow-scripts allow-forms" srcDoc={previewDocument} />
            : <div className="studio-empty" role="status">{failedPreviewProjectId === project.id ? "Preview is unavailable until the build succeeds." : "Preparing preview…"}</div>}
        </div>
      </div>
    ),
  };

  const durableHistoryAvailable = Boolean(ownerSession.ownerId && project.id);
  const agentBody = <AgentPanel thread={agentThread} sessionConfig={agentSession} onOpenSettings={() => setSettingsOpen(true)} suggestions={suggestedChanges(project)} proposalReady={proposalReady} proposalError={proposalError} recoverAvailable={durableRecoveryStaging && durableKeyReady} historyAvailable={durableHistoryAvailable} staleRecovery={staleRecoveryReview} restoredProposal={restoredProposalReview} onRedoRestore={() => void redoRestoredProposal()} applyBlocked={durableApplyBlocked} onStartLinkedAttempt={() => void startLinkedRecoveryAttempt()} onOpenHistory={() => setDurableHistoryOpen(true)} />;
  const agentPanel: PanelRender = {
    id: "agent",
    title: "Describe",
    icon: <Sparkles size={12} />,
    body: agentBody,
  };
  const describedRefusal = agentThread.footer.kind === "blocked" && !(rail || shownSection === "agent");
  const openDeploy = () => {
    showDeployDialog();
    if (activeDeployment && !pendingPublications.current.has(project.id)) void platformMcp.call<{ deployment: DeploymentReceipt | null }>("project_inspect", { projectId: project.id })
      .then((inspected) => { if (inspected.deployment) setDeployments((current) => ({ ...current, [project.id]: inspected.deployment! })); }, () => {});
  };
  const moreItems: MenuItem[] = [
    ...(compact && activeDeployment ? [{ label: "Open the app", icon: <ExternalLink size={14} />, onSelect: () => { window.open(activeDeployment.url, "_blank", "noopener,noreferrer"); } }] : []),
    { label: exporting ? "Exporting…" : "Export", icon: <Download size={14} />, disabled: exporting, onSelect: () => void exportProject() },
    { label: "App settings", icon: <Settings2 size={14} />, onSelect: () => { setAppSettingsSection("addresses"); setAppSettingsOpen(true); } },
    { label: ownerSession.state === "signed-in" ? "Owner account" : "Owner sign-in", icon: <UserRound size={14} />, onSelect: () => { window.location.href = signInHref; } },
    { label: "Start over…", icon: <RotateCcw size={14} />, danger: true, onSelect: () => setResetOpen(true) },
  ];
  const crumbProjects = switcherProjects(projects, missing, deployments);

  return (
    <div className={`workshop ${compact ? "is-compact" : ""} ${rail ? "has-rail" : ""} ${railFolded ? "has-rail-strip" : ""} stage-${shownSection}`}>
      <header className="topbar">
        <a className="brand" href="/" aria-label="Konae, projects" onClick={(event) => {
          if (event.button !== 0 || event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
          event.preventDefault();
          goToProjects();
        }}>
          <span className="brand-mark"><Box size={17} strokeWidth={2.4} /></span>
          <span>konae</span>
        </a>

        <div className="topbar-place">
          <ProjectCrumb
            current={{ id: project.id, name: project.name }}
            projects={crumbProjects}
            onProjects={goToProjects}
            onOpen={(id) => projects.some((item) => item.id === id) ? openProject(id) : openEditorRoute(id)}
          />
          <AppStatus className="topbar-status" url={activeDeployment?.url} publishedAt={activeDeployment ? releasedAt(activeDeployment) : undefined} />
          {undeployed && <UndeployedMarker className="topbar-changes" onDeploy={openDeploy} />}
        </div>

        <div className="top-actions">
          {exporting && <span className="save-state" role="status"><RefreshCw size={12} className="spin" /> Exporting</span>}
          {!saved && <span
            className={`save-state ${saveError ? "is-failed" : ""}`}
            title={saveError || undefined}
            role={saveError ? "alert" : undefined}
          >
            {saveError ? <CircleAlert size={12} /> : <RefreshCw size={12} className="spin" />}
            {saveError ? "Not saved" : "Saving"}
          </span>}
          {saveError && <Button onClick={retrySave} disabled={pendingSaves.current > 0}>Retry save</Button>}
          {managedBuild.enabled && <Button onClick={managedBuild.openConsole}>Build console</Button>}
          <Button variant={quietDeploy ? "secondary" : "primary"} className={`deploy-button${quietDeploy ? " is-quiet" : ""}`} title={actionsRefusal ? `Deploy is refused: ${actionsRefusal}` : undefined} onClick={openDeploy}><Rocket size={15} aria-hidden="true" /> <span>{activeDeployment ? "Deploy changes" : "Deploy"}</span></Button>
          <Menu label="More" trigger={<><MoreHorizontal size={15} aria-hidden="true" /><span className="more-label">More</span></>} triggerClassName="more-button" items={moreItems} />
          <AccountChip session={ownerSession} href={signInHref} />
        </div>
      </header>

      <nav className="section-bar" aria-label="Workspace sections">
        <TabBar
          label="Sections"
          items={compact ? navItems.filter((item) => item.id === "preview" || item.id === "agent" || item.id === compactPanel) : navItems}
          value={shownSection}
          onChange={(id) => show(id)}
          end={<>
            {!compact && (shownSection === "preview" || shownSection === "code") && previewTools}
            {compact
              ? <Menu label="Tools" align="end" triggerClassName="tools-button" trigger={<><FolderTree size={14} aria-hidden="true" /> Tools</>} items={[
                ...sections.filter((section) => section.id !== "preview" && section.id !== "agent").map((section) => ({ label: section.label, current: compactPanel === section.id, onSelect: () => show(section.id) })),
                { label: "Usage", onSelect: () => { window.location.href = usageHref; } },
              ]} />
              : <a className="usage-link" href={usageHref}><BarChart3 size={14} aria-hidden="true" /> Usage</a>}
          </>}
        />
      </nav>

      <div className="stage-notices" role="region" aria-label="Workspace notices" tabIndex={0}>
        {workspaceNotice && <Alert tone="danger" action={<Button size="sm" onClick={() => onWorkspaceNotice("")}>Dismiss</Button>}>{workspaceNotice}</Alert>}
        {operationError && <Alert tone="danger" action={<Button size="sm" onClick={() => setOperationError("")}>Dismiss</Button>}>{operationError}</Alert>}
        {sourceConflict && <Alert tone="warning" action={<Button size="sm" onClick={() => void reloadConflictingSources()}>Reload saved sources</Button>}>This app changed on another machine. Your draft is still here. Reload the saved sources to continue.</Alert>}
        {exportAhead && <Alert tone="warning" title="The export runs your last deploy" action={<Button size="sm" onClick={() => setExportAhead(false)}>Dismiss</Button>}>The folder holds your saved files. An app started from it runs your last deploy. Deploy changes, then export again, to make them match.</Alert>}
        {describedRefusal && agentThread.footer.kind === "blocked" && (
          <Alert tone="danger" title="A check refused the proposed change" action={<Button size="sm" onClick={() => show("agent")}>Open Describe</Button>}>
            {agentThread.footer.message}{agentThread.footer.detail && <span className="gate-refusal-detail">{agentThread.footer.detail}</span>}
          </Alert>
        )}
        {agentThread.footer.kind === "validated" && agentThread.footer.owner && (
          <Alert tone="warning" title="Apply works. Deploy waits for a secret" action={<Button size="sm" onClick={() => { setAuthView("integrations"); show("auth"); }}>Open Access &gt; Integrations</Button>}>
            {agentThread.footer.owner.message}{agentThread.footer.owner.detail && <span className="gate-refusal-detail">{agentThread.footer.owner.detail}</span>}
          </Alert>
        )}
      </div>

      <WorkbenchLayout layout={displayedLayout} compact={compact} onLayoutChange={updateLayout} panels={[codePanel, capabilityPanel("data", "Data", <Database size={11} />), capabilityPanel("files", "Uploads", <FolderOpen size={11} />), capabilityPanel("auth", "Access", <UserRound size={11} />), activityPanel, previewPanel, ...(rail ? [] : [agentPanel])]} />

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

      {appSettingsOpen && <AppSettingsDialog fallback={<Dialog title="App settings" onClose={() => setAppSettingsOpen(false)}><div className="ui-dialog-body"><LoadingBlock label="Loading app settings" rows={3} /></div></Dialog>} key={`${project.id}-${domainVersion}`} projectId={project.id} projectName={project.name} section={appSettingsSection} onSectionChange={setAppSettingsSection} modules={project.modules} files={Object.keys(project.files)} search={{
        schema: project.files["schema.sql"],
        source: project.files["search.json"],
        onSave: (source) => setProject((current) => ({
          ...current,
          updatedAt: Date.now(),
          files: { ...current.files, "search.json": source },
        })),
      }} deploymentId={activeDeployment?.id} importTarget={activeDeployment ? { project: { id: project.id, name: project.name, slug: project.slug }, visibility: activeDeployment.manifest.visibility, onImported: () => window.location.reload() } : undefined} onClose={() => { setAppSettingsSection("addresses"); setAppSettingsOpen(false); }} onSignedOut={refreshOwnerSession} onAddressMoved={(url) => setDeployments((current) => current[project.id] ? { ...current, [project.id]: { ...current[project.id]!, url } } : current)} signInHref={signInHref} onExport={() => { setAppSettingsSection("addresses"); setAppSettingsOpen(false); void exportProject(); }} />}

      {platformConfirmation && <Dialog title="Allow the agent to do this?" description={project.name} onClose={() => { resolvePlatformConfirmation.current?.(false); resolvePlatformConfirmation.current = null; setPlatformConfirmation(null); }} footer={<>
        <Button onClick={() => { resolvePlatformConfirmation.current?.(false); resolvePlatformConfirmation.current = null; setPlatformConfirmation(null); }}>Cancel</Button>
        <Button variant="primary" onClick={() => { resolvePlatformConfirmation.current?.(true); resolvePlatformConfirmation.current = null; setPlatformConfirmation(null); }}>Allow</Button>
      </>}><div className="ui-dialog-body"><p style={{ overflowWrap: "anywhere" }}>{platformConfirmation.summary}</p><p>It runs as you, on this app only, through <code>{platformConfirmation.tool}</code>.</p></div></Dialog>}

      {managedBuild.open && <BuildConsole key={project.id} {...managedBuild.console} onClose={managedBuild.closeConsole}
        initialSettings={activeDeployment ? undefined : <InitialBuildSettings project={project} onChange={(selection) => {
          setProject(current => ({ ...current, ...selection, updatedAt: Date.now() }));
        }} />} />}
      {deployOpen && <DeployDialog managedBuild={managedBuild.managed ? {
        artifactDigest: managedBuild.reviewed?.artifactDigest,
        onOpenBuilds: () => { setDeployOpen(false); managedBuild.openConsole(); },
      } : undefined} project={project} deployment={deployment} unchanged={sameAsLive} ownerEmail={ownerSession.email} publishing={publishing} awaitingReadback={pendingPublications.current.has(project.id)} error={deployError} errorCode={deployErrorCode} session={ownerSession} signInHref={signInHref} onClose={closeDeployDialog} current={activeDeployment} onOpenAppSettings={() => { setDeployOpen(false); setAppSettingsSection("addresses"); setAppSettingsOpen(true); }} onDeploy={(visibility, signupMode) => void deploy(visibility, signupMode)} onEditAuth={() => { setDeployOpen(false); setAuthView("rules"); reveal("auth"); }} onOpenActions={() => { setDeployOpen(false); openRefusal(); }} onOpenUsers={() => { setDeployOpen(false); setAuthView("users"); setInviteFocus((count) => count + 1); reveal("auth"); }} onOpenIntegrations={() => { setDeployOpen(false); setAuthView("integrations"); reveal("auth"); }} />}
      {schemaChange && <SchemaChangeDialog change={schemaChange.change} onAnswer={(confirmed) => { schemaChange.resolve(confirmed); setSchemaChange(null); }} />}

      <Dialog
        open={resetOpen}
        title={`Start ${project.name} over?`}
        description={`Every file of ${project.name} goes back to the first example app, and the test rows and uploads in this browser are deleted. The published app keeps its files, rows and accounts.`}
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
  schema: "schema.sql",
  error: "Runtime error",
  unhandledrejection: "Unhandled rejection",
};

const workbenchPanels: PanelId[] = panelIds.filter((id) => id !== "explorer");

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

function sameProjectSourceFiles(expected: MiniAppProject, observed: MiniAppProject) {
  const sorted = (value: Record<string, unknown> | undefined) => JSON.stringify(Object.entries(value ?? {}).sort(([left], [right]) => left.localeCompare(right)));
  return expected.id === observed.id
    && expected.name === observed.name
    && expected.slug === observed.slug
    && sorted(expected.files) === sorted(observed.files)
    && sorted(expected.encodings) === sorted(observed.encodings)
    && JSON.stringify([...(expected.directories ?? [])].sort()) === JSON.stringify([...(observed.directories ?? [])].sort());
}

function fileMetaFor(file: string): { label: string; icon: typeof FileText; language: string } {
  const known = knownFileMeta[file];
  if (known) return known;
  const extension = file.split(".").at(-1)?.toLowerCase();
  const language = extension === "ts" || extension === "tsx" ? "TYPESCRIPT"
    : extension === "css" ? "CSS"
      : extension === "json" ? "JSON"
        : extension === "html" ? "HTML"
          : extension === "js" || extension === "jsx" ? "JAVASCRIPT" : "TEXT";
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
