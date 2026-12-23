import { isUnanswered, McpClient, McpError, platformMcp, type AgentExecution } from "../mcp/client";
import type { MiniAppProject } from "./types";
import type { DeploymentReceipt } from "../deployments/client";
import type { CandidateProject } from "../deployments/source-digest-identity";
import { checkSourceFiles } from "./source-rules";
import { checkSourceUpload } from "./size";
import { isEncoded } from "./source-files";

export type ProjectMetadata = { id: string; name: string; slug: string; manifest?: MiniAppProject["manifest"]; directories?: string[]; updatedAt?: number; purpose?: string; sourceDigest?: string };
type SourceResult = { revision: number; transfer: Parameters<McpClient["download"]>[0] | null; project?: ProjectMetadata; cancelled?: boolean };
export type ReloadedSources = { revision: number; project: MiniAppProject | null; serverSnapshot?: string };
export class SaveSupersededError extends Error { constructor() { super("This save was replaced by a newer draft before it reached the server."); } }
export function isRevisionConflict(error: unknown): boolean {
  return error instanceof Error && error.message.startsWith("Source revision conflict");
}
export function sameProjectSourceFiles(expected: MiniAppProject, observed: MiniAppProject) {
  const sorted = (value: Record<string, unknown> | undefined) => JSON.stringify(Object.entries(value ?? {}).sort(([left], [right]) => left.localeCompare(right)));
  return expected.id === observed.id
    && expected.name === observed.name
    && expected.slug === observed.slug
    && sorted(expected.files) === sorted(observed.files)
    && sorted(expected.encodings) === sorted(observed.encodings)
    && JSON.stringify([...(expected.directories ?? [])].sort()) === JSON.stringify([...(observed.directories ?? [])].sort());
}
export class ProjectCreationUnconfirmed extends Error {
  constructor(options?: ErrorOptions) {
    super("The project inspection did not confirm the created project and its saved source revision. Reload Projects to check it before creating another.", options);
  }
}

export function sourceSavePayload(previous: MiniAppProject | undefined, next: CandidateProject, cachedRevision: number | undefined, expectedRevision: number | undefined, hasSavedSources: boolean): unknown {
  if (!previous || !hasSavedSources || (expectedRevision !== undefined && cachedRevision !== expectedRevision)) return next;
  const files: Record<string, string> = Object.create(null);
  const encodings: Record<string, "base64"> = Object.create(null);
  for (const [path, contents] of Object.entries(next.files)) {
    const wasEncoded = isEncoded(previous, path as never);
    const nowEncoded = isEncoded(next, path as never);
    if (previous.files[path as never] === contents && wasEncoded === nowEncoded) continue;
    files[path] = contents;
    if (nowEncoded) encodings[path] = "base64";
  }
  const removedPaths = Object.keys(previous.files).filter((path) => !Object.hasOwn(next.files, path));
  const { name, slug, directories, manifest, updatedAt, initialSettings } = next;
  const metadata = { name, slug, directories, manifest, updatedAt, ...(initialSettings ? { initialSettings } : {}) };
  return { format: "delta", metadata, files, ...(Object.keys(encodings).length ? { encodings } : {}), removedPaths };
}

type SaveJob = { project: MiniAppProject; snapshot: string; epoch: number; expectedRevision?: number; execution?: AgentExecution; resolve: (revision: number) => void; reject: (error: unknown) => void };
type SourceBase = { revision: number; project: MiniAppProject; snapshot: string };
type SourceState = { revision: number; hasSources: boolean; base?: SourceBase };

export async function readOwnerProjectCount(ownerId?: string): Promise<number> {
  const client = ownerId ? new McpClient("/mcp", { ownerId }) : platformMcp;
  const result = await client.call<{ projects: { project: ProjectMetadata }[] }>("projects_list");
  return result.projects.length;
}

export class ProjectSources {
  private readonly client: McpClient;
  private readonly sources = new Map<string, SourceState>();
  private readonly epochs = new Map<string, number>();
  private readonly reloading = new Set<string>();
  private readonly pending = new Map<string, SaveJob>();
  private readonly running = new Set<string>();
  private readonly controllers = new Map<string, AbortController>();
  private readonly downloads = new Map<string, Set<AbortController>>();
  private readonly unobservedCreates = new Map<string, SourceBase>();
  private readonly unobservedDeletes = new Set<string>();
  private readonly unansweredSaves = new Map<string, SourceBase>();

  constructor(ownerId: string, endpoint = "/mcp", fetcher?: typeof fetch) { this.client = new McpClient(endpoint, { ownerId, fetch: fetcher }); }

  revision(projectId: string) { return this.sources.get(projectId)?.revision; }
  isLoaded(projectId: string) { return this.document(projectId) !== undefined; }
  hasSources(projectId: string) { return this.sources.get(projectId)?.hasSources ?? false; }
  awaitsAnswer(projectId: string) { return this.unansweredSaves.has(projectId); }
  document(projectId: string) { return this.currentBase(projectId)?.project; }

  private currentBase(projectId: string): SourceBase | undefined {
    const saved = this.sources.get(projectId);
    return saved?.hasSources && saved.base?.revision === saved.revision ? saved.base : undefined;
  }

  markPublished(projectId: string, revision: number, project?: MiniAppProject) {
    if (project) {
      this.cacheSources(projectId, revision, project);
    } else {
      this.noteSourceMetadata(projectId, revision, this.hasSources(projectId));
    }
  }

  async load() {
    type ListedProject = { project: { id: string; name: string; slug: string }; sources?: ProjectMetadata | null; sourcesRevision?: number; deployment?: DeploymentReceipt | null };
    let result: { projects: ListedProject[] };
    try {
      result = await this.client.call<{ projects: ListedProject[] }>("projects_list", { includeMetadata: true });
    } catch (error) {
      if (!(error instanceof McpError) || error.message !== "Unknown argument includeMetadata.") throw error;
      result = await this.client.call<{ projects: ListedProject[] }>("projects_list");
    }

    const missing: ProjectMetadata[] = [];
    const projects: MiniAppProject[] = [];
    const deployments: Record<string, DeploymentReceipt> = {};
    for (const entry of result.projects) {
      const { project } = entry;
      let { sources, deployment } = entry;
      let revision = sources ? entry.sourcesRevision ?? 0 : 0;
      if (!("sources" in entry)) {
        const inspected = await this.client.call<{ deployment: DeploymentReceipt | null }>("project_inspect", { projectId: project.id });
        const saved = await this.client.call<SourceResult>("project_sources_read", { projectId: project.id, metadataOnly: true });
        deployment = inspected.deployment;
        sources = saved.project;
        revision = saved.revision;
      }
      if (deployment) deployments[project.id] = deployment;
      this.noteSourceMetadata(project.id, revision, Boolean(sources));
      if (!sources) { missing.push({ ...project, manifest: { version: 1, visibility: "private" } as MiniAppProject["manifest"] }); continue; }
      const stub: MiniAppProject = {
        id: sources.id, name: sources.name, slug: sources.slug,
        metadataOnly: { sourceDigest: sources.sourceDigest, visibility: sources.manifest?.visibility },
        files: {}, encodings: {}, directories: sources.directories ?? [],
        manifest: sources.manifest ?? ({ version: 1, visibility: "private" } as MiniAppProject["manifest"]), updatedAt: sources.updatedAt ?? 0,
...(sources.purpose ? { purpose: sources.purpose } : {}) };
      projects.push(stub);
    }
    return { projects, missing, deployments };
  }

  async loadProject(projectId: string, signal?: AbortSignal): Promise<MiniAppProject | null> {
    const cached = this.document(projectId);
    if (cached) return cached;
    const epoch = this.epochs.get(projectId);
    const beforeRead = this.sources.get(projectId);
    const { signal: activeSignal, read, finish } = this.trackSourceRead(projectId, signal);
    try {
      const { revision, project: source } = await read();
      activeSignal.throwIfAborted();
      if (epoch !== this.epochs.get(projectId)) throw new Error("This project source read was canceled.");
      const currentSources = this.sources.get(projectId);
      if (!source && (currentSources === beforeRead || (currentSources?.hasSources === false && currentSources.revision === revision))) {
        this.sources.set(projectId, { revision, hasSources: false });
        return null;
      }
      const knownRevision = currentSources?.revision;
      if (!source || (knownRevision !== undefined && revision < knownRevision)) {
        const current = this.document(projectId);
        if (current) return current;
        throw new Error("Saved sources changed while they were loading. Try again.");
      }
      this.cacheSources(projectId, revision, source);
      return source;
    } finally {
      finish();
    }
  }

  private trackSourceRead(projectId: string, signal?: AbortSignal) {
    const controller = new AbortController();
    const active = this.downloads.get(projectId) ?? new Set<AbortController>();
    active.add(controller);
    this.downloads.set(projectId, active);
    const activeSignal = signal ? AbortSignal.any([signal, controller.signal]) : controller.signal;
    const requestId = crypto.randomUUID();
    const cancelRead = () => { void this.client.cancelSourceRead(projectId, requestId).catch(() => {}); };
    activeSignal.addEventListener("abort", cancelRead, { once: true });
    return {
      signal: activeSignal,
      read: () => this.readSavedSources(projectId, requestId, activeSignal),
      finish: () => {
        activeSignal.removeEventListener("abort", cancelRead);
        active.delete(controller);
        if (!active.size) this.downloads.delete(projectId);
      } };
  }

  async inspectRevision(projectId: string) {
    const inspected = await this.client.call<{ sourcesRevision: number }>("project_inspect", { projectId });
    return inspected.sourcesRevision;
  }

  async observeSaved(projectId: string, execution?: AgentExecution): Promise<{ revision: number; project: MiniAppProject | null }> {
    return this.readSavedSources(projectId, crypto.randomUUID(), undefined, execution);
  }

  private async readSavedSources(projectId: string, requestId: string, signal?: AbortSignal, execution?: AgentExecution) {
    const args = { projectId, requestId };
    const saved = await (execution ? this.client.callForAgent<SourceResult>("project_sources_read", args, execution) : this.client.call<SourceResult>("project_sources_read", args));
    if (signal?.aborted && saved.transfer) await this.client.cancel(saved.transfer.transferId).catch(() => {});
    signal?.throwIfAborted();
    if (saved.cancelled) throw new Error("This project source read was canceled.");
    const project = saved.transfer ? await this.downloadSources(projectId, saved.transfer, signal) : null;
    return { revision: saved.revision, project };
  }

  private async downloadSources(projectId: string, transfer: NonNullable<SourceResult["transfer"]>, signal?: AbortSignal): Promise<MiniAppProject> {
    const bytes = await this.client.download(transfer, signal, { parallel: true });
    const project = JSON.parse(new TextDecoder().decode(bytes)) as MiniAppProject;
    if (project.id !== projectId) throw new Error("The saved source does not match its project.");
    return project;
  }

  async reload(projectId: string): Promise<ReloadedSources> {
    if (this.reloading.has(projectId)) throw new Error("Saved sources are already loading.");
    const epoch = (this.epochs.get(projectId) ?? 0) + 1;
    this.epochs.set(projectId, epoch);
    this.reloading.add(projectId);
    const { signal, read, finish } = this.trackSourceRead(projectId);
    const pending = this.pending.get(projectId);
    if (pending) { this.pending.delete(projectId); pending.reject(new Error("This save was canceled by a source reload.")); }
    this.controllers.get(projectId)?.abort();
    try {
      while (this.running.has(projectId)) await new Promise((resolve) => setTimeout(resolve, 0));
      const saved = await read();
      signal.throwIfAborted();
      return saved.project ? { ...saved, serverSnapshot: JSON.stringify(saved.project) } : saved;
    } catch (error) {
      this.reloading.delete(projectId);
      throw error;
    } finally {
      finish();
    }
  }

  acceptReload(projectId: string, saved: ReloadedSources) {
    if (!this.reloading.has(projectId)) throw new Error("The source reload is no longer active.");
    if (saved.project) {
      this.cacheSources(projectId, saved.revision, saved.project, saved.serverSnapshot);
    } else {
      this.sources.set(projectId, { revision: saved.revision, hasSources: false });
    }
    this.reloading.delete(projectId);
  }

  cancelReload(projectId: string) { this.reloading.delete(projectId); }

  save(project: MiniAppProject): Promise<number> {
    return this.queueSave(project);
  }

  saveExpected(project: MiniAppProject, expectedRevision: number, execution?: AgentExecution): Promise<number> {
    if (!Number.isSafeInteger(expectedRevision) || expectedRevision < 0) return Promise.reject(new Error("The proposal's saved source revision is invalid."));
    return this.queueSave(project, expectedRevision, execution);
  }

  private queueSave(project: MiniAppProject, expectedRevision?: number, execution?: AgentExecution): Promise<number> {
    if (this.reloading.has(project.id)) return Promise.reject(new Error("Saved sources are loading. Resolve the source conflict before saving this draft."));
    const snapshot = JSON.stringify(project);
    const saved = this.currentBase(project.id);
    if (saved?.snapshot === snapshot && (expectedRevision === undefined || saved.revision === expectedRevision)
      && !this.running.has(project.id) && !this.pending.has(project.id)) return Promise.resolve(saved.revision);
    try {
      checkSourceFiles(project);
      checkSourceUpload(new TextEncoder().encode(snapshot).length);
    } catch (error) {
      return Promise.reject(error);
    }
    const epoch = this.epochs.get(project.id) ?? 0;
    return new Promise((resolve, reject) => {
      const obsolete = this.pending.get(project.id);
      if (expectedRevision !== undefined && obsolete && obsolete.expectedRevision === undefined) {
        reject(new Error("A hand-edited source save is already queued. Keep that draft and revalidate the recovered proposal against its saved result."));
        return;
      }
      if (obsolete) obsolete.reject(new SaveSupersededError());
      this.pending.set(project.id, { project, snapshot, epoch, expectedRevision, execution, resolve, reject });
      void this.pump(project.id);
    });
  }

  private async pump(projectId: string): Promise<void> {
    if (this.running.has(projectId)) return;
    this.running.add(projectId);
    try {
      while (this.pending.has(projectId)) {
        const job = this.pending.get(projectId)!;
        this.pending.delete(projectId);
        try {
          const saved = this.currentBase(projectId);
          if (job.expectedRevision === undefined && saved?.snapshot === job.snapshot) job.resolve(saved.revision);
          else job.resolve(await this.saveOne(projectId, job));
        }
        catch (error) { job.reject(error); }
      }
    } finally {
      this.running.delete(projectId);
      if (this.pending.has(projectId)) void this.pump(projectId);
    }
  }

  private async saveOne(projectId: string, job: SaveJob): Promise<number> {
    const checkEpoch = () => {
      if (job.epoch !== (this.epochs.get(projectId) ?? 0) || this.reloading.has(projectId)) throw new Error("This save was superseded by a source reload.");
    };
    checkEpoch();
    const controller = new AbortController();
    this.controllers.set(projectId, controller);
    const project = job.project;
    try {
      let creation = this.unobservedCreates.get(projectId);
      if (job.expectedRevision === undefined && this.revision(projectId) === undefined && !creation) {
        const bytes = new TextEncoder().encode(job.snapshot);
        const upload = await this.client.upload(bytes, undefined, undefined, controller.signal);
        try {
          checkEpoch();
          const created = await this.client.call<{ id: string; sourcesRevision: number }>("project_create", { projectId, name: project.name, slug: project.slug, manifest: project.manifest, sourcesTransferId: upload.transferId }, controller.signal);
          if (created.id !== projectId || !Number.isSafeInteger(created.sourcesRevision) || created.sourcesRevision < 1) {
            throw new ProjectCreationUnconfirmed();
          }
          creation = { revision: created.sourcesRevision, project, snapshot: job.snapshot };
          this.unobservedCreates.set(projectId, creation);
        } finally { await this.client.cancel(upload.transferId).catch(() => {}); }
      }
      if (creation && job.expectedRevision === undefined) {
        checkEpoch();
        const observed = await this.client.call<{ project: ProjectMetadata; sourcesRevision: number }>("project_inspect", { projectId }, controller.signal)
          .catch((cause) => { throw new ProjectCreationUnconfirmed({ cause }); });
        checkEpoch();
        const latest = this.revision(projectId);
        if (observed.project?.id !== projectId || observed.sourcesRevision !== creation.revision
          || (latest !== undefined && latest > observed.sourcesRevision)) {
          throw new ProjectCreationUnconfirmed();
        }
        this.cacheSources(projectId, creation.revision, creation.project, creation.snapshot);
        if (job.snapshot === creation.snapshot) return creation.revision;
      }
      const unanswered = this.unansweredSaves.get(projectId);
      if (unanswered && job.expectedRevision === undefined) {
        const observed = await this.readSavedSources(projectId, crypto.randomUUID(), controller.signal);
        checkEpoch();
        this.unansweredSaves.delete(projectId);
        if (observed.project && observed.revision > unanswered.revision && sameProjectSourceFiles(unanswered.project, observed.project)) {
          this.cacheSources(projectId, observed.revision, unanswered.project, unanswered.snapshot);
          if (job.snapshot === unanswered.snapshot) return observed.revision;
        }
      }
      const saved = this.sources.get(projectId);
      const revision = job.expectedRevision ?? saved?.revision;
      if (revision === undefined) throw new ProjectCreationUnconfirmed();
      const base = saved?.base;
      if (job.expectedRevision === undefined && base && base.revision !== revision) {
        throw new Error("Saved sources changed before this draft could be saved. Reload the saved sources before retrying.");
      }
      const previous = base ? JSON.parse(base.snapshot) as MiniAppProject : undefined;
      const payload = sourceSavePayload(previous, project, base?.revision, revision, saved?.hasSources ?? false);
      const bytes = new TextEncoder().encode(JSON.stringify(payload));
      checkSourceUpload(bytes.length);
      const upload = await this.client.upload(bytes, projectId, undefined, controller.signal);
      try {
        checkEpoch();
        const saveArgs = { projectId, transferId: upload.transferId, expectedRevision: revision };
        const result = await (job.execution ? this.client.callForAgent<{ revision: number }>("project_sources_save", saveArgs, job.execution, controller.signal) : this.client.call<{ revision: number }>("project_sources_save", saveArgs, controller.signal));
        checkEpoch();
        this.cacheSources(projectId, result.revision, project, job.snapshot);
        return result.revision;
      } catch (error) {
        if (isUnanswered(error)) this.unansweredSaves.set(projectId, { revision, project, snapshot: job.snapshot });
        throw error;
      } finally { await this.client.cancel(upload.transferId).catch(() => {}); }
    } catch (error) {
      if (job.epoch !== (this.epochs.get(projectId) ?? 0) || this.reloading.has(projectId)) throw new Error("This save was superseded by a source reload.");
      throw error;
    } finally {
      if (this.controllers.get(projectId) === controller) this.controllers.delete(projectId);
    }
  }

  private cacheSources(projectId: string, revision: number, project: MiniAppProject, snapshot = JSON.stringify(project)) {
    this.unobservedCreates.delete(projectId);
    this.unansweredSaves.delete(projectId);
    this.sources.set(projectId, { revision, hasSources: true, base: { revision, project, snapshot } });
  }

  private noteSourceMetadata(projectId: string, revision: number, hasSources: boolean) {
    const previous = this.sources.get(projectId);
    if (previous && previous.revision > revision) return;
    this.sources.set(projectId, { revision, hasSources, base: previous?.base });
  }

  cancelProject(projectId: string) {
    const pending = this.pending.get(projectId);
    if (pending) { this.pending.delete(projectId); pending.reject(new Error("This queued save was canceled because the editor is closing.")); }
    this.controllers.get(projectId)?.abort();
    for (const controller of this.downloads.get(projectId) ?? []) controller.abort();
  }

  cancelAll() { for (const projectId of new Set([...this.pending.keys(), ...this.controllers.keys(), ...this.downloads.keys()])) this.cancelProject(projectId); }

  async deleteProject(projectId: string, name: string): Promise<void> {
    this.cancelProject(projectId);
    while (this.running.has(projectId)) await new Promise((resolve) => setTimeout(resolve, 0));
    if (!this.unobservedDeletes.has(projectId)) {
      await this.client.call("project_delete", { projectId, name });
      this.unobservedDeletes.add(projectId);
    }
    const listed = await this.client.call<{ projects: { project: ProjectMetadata }[] }>("projects_list");
    if (listed.projects.some(({ project }) => project.id === projectId)) throw new Error("The Kernel still lists this project. Reload and try again.");
    this.unobservedDeletes.delete(projectId);
    this.unobservedCreates.delete(projectId);
    this.unansweredSaves.delete(projectId);
    this.sources.delete(projectId);
  }

  retry(projectId: string) { this.cancelProject(projectId); }
}
