import { useEffect, useRef, useState, useSyncExternalStore } from "react";
import type { ManagedBuildRequest } from "../agent/tools";
import { materializeScratchProject } from "../agent/apply";
import { readModuleStates } from "../deployments/client";
import type { ReviewedBuild } from "../deployments/release";
import { freezeCandidate, type CandidateProject } from "../deployments/source-digest-identity";
import { directoriesForFiles } from "../lib/project-files";
import type { ProjectSources } from "../lib/project-sources";
import { isEncoded, keptEncodings } from "../lib/source-files";
import type { MiniAppProject } from "../lib/types";
import { McpError, platformMcp } from "../mcp/client";
import {
  cancelProjectBuild, editProjectDependencies, lookupProjectBuild, ProjectBuildReadError, readProjectBuild, readProjectBuildLogPage, readProjectBuildSources,
  readProjectDependencyDiff, resumeProjectBuild, startProjectBuild, type ProjectBuildClient, type ProjectBuildRun,
  type ProjectDependencyEdit,
} from "../mcp/project-build";
import { ProjectBuildHistory } from "./project-build-history";

type BuildSession = {
  managedBuilds?: boolean;
  buildWorkerAvailable?: boolean;
  can?: { projectBuild?: boolean; projectBuildRead?: boolean; projectBuildReview?: boolean; projectBuildCancel?: boolean; projectDependenciesEdit?: boolean; write?: boolean };
};
type BuildScope = {
  ownerId: string;
  projectId: string;
  draft: MiniAppProject;
  project: () => MiniAppProject;
  deploymentId: () => string | undefined;
  sources: ProjectSources;
  onSaved: (before: MiniAppProject, after: MiniAppProject, revision: number) => void;
  active: boolean;
};

type DestinationReview = ReviewedBuild & { url: string; expiresAt: number; visited: boolean };
type DependencyEdit = Pick<ProjectDependencyEdit, "root" | "package" | "version">;

async function buildSession(client: Pick<ProjectBuildClient, "call">, signal?: AbortSignal): Promise<BuildSession> {
  return client.call<BuildSession>("session_inspect", {}, signal);
}

export function inspectedCandidate(project: MiniAppProject, deploymentId: string | undefined): CandidateProject {
  const candidate: CandidateProject = project;
  if (deploymentId) {
    const { initialSettings, ...deployed } = candidate;
    return deployed;
  }
  if (!project.modules) return candidate;
  return { ...candidate, initialSettings: { ...candidate.initialSettings, modules: { ...project.modules, ...candidate.initialSettings?.modules } } };
}

export async function freezeEditorCandidate(project: MiniAppProject, scope: { ownerId: string; baseRevision: number; deploymentId?: string }) {
  const { deploymentId, ownerId, baseRevision } = scope;
  return freezeCandidate(inspectedCandidate(project, deploymentId), {
    ownerId, baseRevision,
    modules: deploymentId ? await readModuleStates(deploymentId) : {},
  });
}

function requirePermission(session: BuildSession, permission: keyof NonNullable<BuildSession["can"]>) {
  if (session.can?.[permission] !== true) throw new Error(`The installation did not grant ${permission} for this session.`);
}

function connectionInterrupted(error: unknown) {
  return error instanceof TypeError || error instanceof McpError && error.status !== undefined && error.status >= 500;
}

function currentCandidate(scope: BuildScope, project: MiniAppProject, baseRevision: number) {
  return freezeEditorCandidate(project, { ownerId: scope.ownerId, baseRevision, deploymentId: scope.deploymentId() });
}

export function useProjectBuilds(scope: BuildScope) {
  const histories = useRef(new Map<string, ProjectBuildHistory>());
  const scopeKey = JSON.stringify([scope.ownerId, scope.projectId]);
  if (!histories.current.has(scopeKey)) histories.current.set(scopeKey, new ProjectBuildHistory(scope.ownerId, scope.projectId));
  const history = histories.current.get(scopeKey)!;
  const { entries, selectedId } = useSyncExternalStore(history.subscribe, history.snapshot);
  const scopeRef = useRef(scope);
  scopeRef.current = scope;
  const [dialogs, setDialogs] = useState(new Map<ProjectBuildHistory, boolean>());
  const [session, setSession] = useState<{ history: ProjectBuildHistory; value: BuildSession }>();
  const [error, setError] = useState<{ history: ProjectBuildHistory; message: string }>();
  const [reconnect, setReconnect] = useState(0);
  const [busy, setBusy] = useState<ProjectBuildHistory | null>(null);
  const pending = useRef(new Set<ProjectBuildHistory>());
  const [destination, setDestination] = useState<{ history: ProjectBuildHistory; buildId: string; review: DestinationReview }>();
  const [diff, setDiff] = useState<{ history: ProjectBuildHistory; buildId: string; files: Record<string, string> }>();
  const draft = scope.draft;
  const [identity, setIdentity] = useState<{ history: ProjectBuildHistory; project: MiniAppProject; digest: string }>();
  const open = scope.active && (dialogs.get(history) ?? history.wasOpen());
  const permissions = session?.history === history ? session.value : undefined;
  const can = permissions?.can;
  const workerUnavailable = permissions?.managedBuilds === true && permissions.buildWorkerAvailable === false;
  const selected = entries.find(({ run }) => run.buildId === selectedId);
  const currentDigest = identity?.history === history && identity.project === draft ? identity.digest : null;
  const review = destination?.history === history && destination.review.expiresAt > Date.now() ? destination : undefined;
  const reviewed = review?.buildId === selectedId && review?.review.visited && review.review.candidateDigest === currentDigest ? review.review : undefined;

  useEffect(() => {
    if (!scope.active) return;
    const controller = new AbortController();
    const update = () => {
      void buildSession(platformMcp, controller.signal).then((value) => {
        if (!controller.signal.aborted) setSession({ history, value });
      }, () => {
        if (!controller.signal.aborted) setSession(undefined);
      });
    };
    update();
    window.addEventListener("focus", update);
    window.addEventListener("online", update);
    return () => {
      controller.abort();
      window.removeEventListener("focus", update);
      window.removeEventListener("online", update);
    };
  }, [scope.active, history, reconnect]);

  const needIdentity = open || Boolean(review);
  const deploymentId = scope.deploymentId();
  useEffect(() => {
    if (!scope.active || !needIdentity) return;
    let active = true;
    const currentScope = scopeRef.current;
    const revision = currentScope.sources.revision(draft.id);
    if (revision !== undefined) void currentCandidate(currentScope, draft, revision).then((candidate) => {
      if (active) setIdentity({ history, project: draft, digest: candidate.candidateDigest });
    }, () => {
      if (active) setIdentity(undefined);
    });
    return () => { active = false; };
  }, [scope.active, history, draft, needIdentity, deploymentId, reconnect]);

  const finished = Boolean(selected?.run.result);
  const canRead = can?.projectBuildRead === true;
  useEffect(() => {
    if (!open || !selectedId || !canRead || finished) return;
    const controller = new AbortController();
    const options = { signal: controller.signal, waitMs: 15_000 };
    let failures = 0;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const read = async () => {
      try {
        const { run, baseRevision } = history.get(selectedId);
        if (run.result) return;
        const observed = await readProjectBuild(platformMcp, run, options);
        if (controller.signal.aborted) return;
        if (failures) setError(undefined);
        failures = 0;
        history.record(observed, baseRevision);
        if (!observed.result) timer = setTimeout(read, observed.cursor === run.cursor ? 200 : 0);
      } catch (failure) {
        if (controller.signal.aborted) return;
        setError({ history, message: errorMessage(failure) });
        if (connectionInterrupted(failure)) timer = setTimeout(read, Math.min(8000, 500 * 2 ** failures++));
      }
    };
    void read();
    return () => { controller.abort(); clearTimeout(timer); };
  }, [open, canRead, history, selectedId, finished, reconnect]);

  useEffect(() => {
    if (!open || !selected) return;
    if (!selected.run.result?.dependencyDiff && !selected.run.result?.dependencyDiffDigest) return;
    const controller = new AbortController();
    void readProjectDependencyDiff(platformMcp, selected.run, controller.signal).then((value) => {
      if (!controller.signal.aborted) setDiff({ history, buildId: selected.run.buildId, files: value.files });
    }, (failure) => {
      if (!controller.signal.aborted) setError({ history, message: errorMessage(failure) });
    });
    return () => controller.abort();
  }, [open, history, selected?.run, reconnect]);

  function perform(task: () => Promise<unknown>) {
    if (pending.current.has(history)) return;
    pending.current.add(history);
    setBusy(history);
    setError(undefined);
    void task().catch(failure => setError({ history, message: errorMessage(failure) })).finally(() => {
      pending.current.delete(history);
      setBusy(current => current === history ? null : current);
    });
  }

  async function recordAdmission(request: Promise<ProjectBuildRun>, revision: number, selection: number, requestId: string) {
    try {
      const observed = await request;
      history.record(observed, revision, selection);
      history.admitted(requestId);
      return observed;
    } catch (failure) {
      if (failure instanceof ProjectBuildReadError) {
        history.record(failure.run, revision, selection);
        history.admitted(requestId);
      }
      throw failure;
    }
  }

  async function start(project: MiniAppProject, client: ProjectBuildClient, signal?: AbortSignal, id?: string, observedBase?: number) {
    const selection = history.beginSelection();
    const currentScope = scopeRef.current;
    if (project.id !== history.projectId || !currentScope.active || currentScope.projectId !== project.id) throw new Error("Open this project before building its candidate.");
    requirePermission(await buildSession(client, signal), "projectBuild");
    const revision = observedBase ?? currentScope.sources.revision(project.id);
    if (revision === undefined) throw new Error("Read the saved project before building.");
    const frozen = await currentCandidate(currentScope, project, revision);
    const requestId = id ?? history.requestId(JSON.stringify(["build", revision, frozen.candidateDigest]));
    return recordAdmission(startProjectBuild(client, {
      projectId: project.id, baseRevision: revision, candidateDigest: frozen.candidateDigest, snapshot: frozen.project, requestId,
    }, signal), revision, selection, requestId);
  }

  async function knownRun(buildId: string, client: ProjectBuildClient, signal?: AbortSignal) {
    const known = history.snapshot().entries.find(entry => entry.run.buildId === buildId);
    if (known) return known;
    const entry = await lookupProjectBuild(client, { projectId: history.projectId, buildId }, signal);
    history.record(entry.run, entry.baseRevision);
    return entry;
  }

  async function cancel(buildId: string, client: ProjectBuildClient, signal?: AbortSignal) {
    requirePermission(await buildSession(client, signal), "projectBuildCancel");
    const { run, baseRevision } = await knownRun(buildId, client, signal);
    try {
      const observed = await cancelProjectBuild(client, run, signal);
      history.record(observed, baseRevision);
      return observed;
    } catch (failure) {
      if (failure instanceof ProjectBuildReadError) history.record(failure.run, baseRevision);
      throw failure;
    }
  }

  async function agentBuild(project: MiniAppProject, client: ProjectBuildClient, request: ManagedBuildRequest, signal?: AbortSignal, baseRevision?: number) {
    if (request.kind === "start") return start(materializeScratchProject(project, request, request.changedFiles), client, signal, request.requestId, baseRevision);
    if (request.kind === "cancel") return cancel(request.buildId, client, signal);
    requirePermission(await buildSession(client, signal), "projectBuildRead");
    const entry = await knownRun(request.buildId, client, signal);
    const run = request.after === entry.run.cursor ? entry.run : resumeProjectBuild(entry.run, request.after);
    const observed = await readProjectBuild(client, run, { signal, waitMs: request.waitMs });
    if (run === entry.run) history.record(observed, entry.baseRevision);
    return observed;
  }

  async function readCurrent(project = scopeRef.current.project()) {
    const currentScope = scopeRef.current;
    const observedSourcesRevision = await currentScope.sources.inspectRevision(project.id);
    const candidate = await currentCandidate(currentScope, project, observedSourcesRevision);
    if (scopeRef.current.project() !== project || scopeRef.current.projectId !== history.projectId) throw new Error("The draft changed. Build the current candidate before continuing.");
    return { candidateDigest: candidate.candidateDigest, observedSourcesRevision };
  }

  return {
    managed: permissions?.managedBuilds === true,
    enabled: permissions?.managedBuilds === true || canRead && entries.length > 0,
    open,
    openConsole() {
      setError(undefined);
      history.setOpen(true);
      setDialogs(current => new Map(current).set(history, true));
    },
    closeConsole() {
      history.setOpen(false);
      setDialogs(current => new Map(current).set(history, false));
    },
    agentBuild,
    recoverBuild: (run: ProjectBuildRun, baseRevision: number) => history.record(run, baseRevision, history.beginSelection()),
    readCurrent,
    reviewed,
    console: {
      runs: entries.map(({ run }) => run),
      selectedId, currentDigest,
      busy: busy === history, error: error?.history === history ? error.message : "",
      canStart: permissions?.managedBuilds === true && can?.projectBuild === true && !workerUnavailable,
      canReview: can?.projectBuildReview === true,
      workerUnavailable,
      canCancel: can?.projectBuildCancel === true && !selected?.run.cancelRequested,
      canEditDependencies: permissions?.managedBuilds === true && can?.projectDependenciesEdit === true && !workerUnavailable,
      reviewedUrl: review?.buildId === selectedId ? review.review.url : undefined,
      dependencyFiles: draft.files,
      proposedDependencies: diff?.history === history && diff.buildId === selectedId ? diff.files : undefined,
      onSelect(buildId: string) {
        setError(undefined);
        history.select(buildId);
      },
      onStart() { perform(() => start(scopeRef.current.project(), platformMcp)); },
      onCancel(buildId: string) { perform(() => cancel(buildId, platformMcp)); },
      onReconnect() { setError(undefined); setReconnect(value => value + 1); },
      onReadLogPage: canRead ? (buildId: string, after: number, signal: AbortSignal) =>
        readProjectBuildLogPage(platformMcp, history.get(buildId).run, after, signal) : undefined,
      async onReadSource(buildId: string, path: string) {
        const { run } = history.get(buildId);
        const snapshot = await readProjectBuildSources(platformMcp, run);
        const file = Object.hasOwn(snapshot.files, path) ? path : path.replace(/^app\//, "");
        if (!Object.hasOwn(snapshot.files, file) || isEncoded(snapshot, file)) throw new Error("This build does not contain a text file at that path.");
        return snapshot.files[file];
      },
      onReview(buildId: string) {
        perform(async () => {
          const { run } = history.get(buildId);
          const { result } = run;
          const { candidateDigest } = await readCurrent();
          if (!result?.buildRef || candidateDigest !== run.candidateDigest) throw new Error("Build the current candidate before opening its review.");
          const target = await platformMcp.call<Pick<DestinationReview, "url" | "expiresAt" | "buildRef" | "candidateDigest"> & { reviewedArtifactDigest: string }>("project_build_review", {
            projectId: run.projectId, buildRef: result.buildRef, candidateDigest, reviewedArtifactDigest: result.artifactDigest,
          });
          const url = new URL(target.url);
          if (target.buildRef !== result.buildRef || target.candidateDigest !== candidateDigest ||
            target.reviewedArtifactDigest !== result.artifactDigest || !Number.isSafeInteger(target.expiresAt) || target.expiresAt <= Date.now() ||
            !["http:", "https:"].includes(url.protocol) || url.origin === location.origin || url.username || url.password) {
            throw new Error("The destination did not confirm the requested build review.");
          }
          setDestination({ history, buildId, review: { ...target, artifactDigest: result.artifactDigest, inputDigest: run.inputDigest, visited: false } });
        });
      },
      onVisitReview(buildId: string) {
        setDestination(value => value?.history === history && value.buildId === buildId
          ? { ...value, review: { ...value.review, visited: true } }
          : value);
      },
      onEditDependencies(edit: DependencyEdit) {
        const currentScope = scopeRef.current;
        const project = currentScope.project();
        const baseRevision = currentScope.sources.revision(project.id);
        const selection = history.beginSelection();
        perform(async () => {
          requirePermission(await buildSession(platformMcp), "projectDependenciesEdit");
          if (baseRevision === undefined) throw new Error("Read the saved project before editing dependencies.");
          const requestId = history.requestId(JSON.stringify(["dependencies", baseRevision, edit]));
          return recordAdmission(editProjectDependencies(platformMcp, { projectId: project.id, baseRevision, ...edit, requestId }), baseRevision, selection, requestId);
        });
      },
      onApproveDependencies(buildId: string) {
        perform(async () => {
          requirePermission(await buildSession(platformMcp), "write");
          const currentScope = scopeRef.current;
          const project = currentScope.project();
          const { run, baseRevision } = history.get(buildId);
          const current = await readCurrent(project);
          if (current.candidateDigest !== run.candidateDigest || baseRevision !== current.observedSourcesRevision) {
            throw new Error("Saved sources or the draft changed. Run the dependency edit again before approving it.");
          }
          const { files: changes } = await readProjectDependencyDiff(platformMcp, run);
          const files = { ...project.files, ...changes };
          const next = {
            ...project, files, updatedAt: Date.now(),
            directories: [...new Set([...project.directories, ...directoriesForFiles(files)])].sort(),
            encodings: keptEncodings(project.encodings, files, { replaced: Object.keys(changes) }),
          };
          const beforeWrite = await readCurrent(project);
          if (beforeWrite.candidateDigest !== run.candidateDigest || beforeWrite.observedSourcesRevision !== baseRevision) {
            throw new Error("The candidate changed while reading the dependency diff.");
          }
          let revision: number | undefined;
          let writeFailure: unknown;
          try { revision = await currentScope.sources.saveExpected(next, baseRevision); }
          catch (failure) { writeFailure = failure; }
          const observed = await currentScope.sources.observeSaved(project.id);
          const expected = await currentCandidate(currentScope, next, baseRevision);
          const saved = observed.project && await currentCandidate(currentScope, observed.project, observed.revision);
          if (!saved || saved.candidateDigest !== expected.candidateDigest || observed.revision !== (revision ?? baseRevision + 1)) {
            throw writeFailure ?? new Error("The source read-back did not confirm the dependency edit.");
          }
          currentScope.sources.markPublished(project.id, observed.revision, next);
          currentScope.onSaved(project, next, observed.revision);
        });
      },
    },
  };
}

function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}
