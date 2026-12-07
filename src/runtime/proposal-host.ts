import type { MiniAppProject } from "../lib/types";
import { MiniAppRuntimeHost } from "./host";

export type PreviewSource = {
  schema: string;
  actions: string;
  fileAccess?: "app-users";
  search?: string;
};

export function previewHostSource(project: MiniAppProject, search?: string): PreviewSource {
  return {
    schema: project.files["schema.sql"],
    actions: project.files["actions.json"],
    fileAccess: project.modules?.files?.fileAccess as "app-users" | undefined,
    search,
  };
}

export const RECOVERED_PREVIEW_RESET_NOTICE = "Preview was recreated. Test rows, uploaded test files, and actor sessions were reset; saved Project sources and rows were not changed.";

export class ProposalHostLifecycle {
  readonly appliedHost: MiniAppRuntimeHost;
  private proposal: { id: string; host: MiniAppRuntimeHost } | null = null;
  private pendingId: string | null = null;
  private generation = 0;
  private disposalGeneration = 0;
  private disposed = false;

  constructor(appId: string, source: PreviewSource) {
    this.appliedHost = new MiniAppRuntimeHost(appId, source.schema, source.actions, { fileAccess: source.fileAccess, search: source.search });
  }

  get proposalHost() {
    return this.proposal?.host ?? null;
  }

  isProposalReady(id: string) {
    return this.proposal?.id === id;
  }

  prepareProposal(id: string, source: PreviewSource): Promise<MiniAppRuntimeHost | null> {
    return this.prepare(id, () => this.appliedHost.cloneForProposal(id, source.schema, source.actions, source.fileAccess, source.search));
  }

  prepareRecoveredProposal(id: string, source: PreviewSource): Promise<MiniAppRuntimeHost | null> {
    return this.prepare(id, () => MiniAppRuntimeHost.openFreshProposal(id, source.schema, source.actions, source.fileAccess, source.search));
  }

  private async prepare(id: string, open: () => Promise<MiniAppRuntimeHost>): Promise<MiniAppRuntimeHost | null> {
    if (this.disposed) return null;
    const discarding = this.discardProposal();
    const generation = ++this.generation;
    this.pendingId = id;
    try {
      await discarding;
      if (this.disposed || generation !== this.generation) return null;
      const host = await open();
      if (this.disposed || generation !== this.generation) {
        await host.dispose(true);
        return null;
      }
      this.proposal = { id, host };
      return host;
    } finally {
      if (generation === this.generation) this.pendingId = null;
    }
  }

  async discardProposal(id?: string) {
    if (id && this.proposal?.id !== id && this.pendingId !== id) return;
    this.generation += 1;
    this.pendingId = null;
    const proposal = this.proposal;
    this.proposal = null;
    await proposal?.host.dispose(true);
  }

  async applyProposal(id: string, source: PreviewSource) {
    if (!this.isProposalReady(id) || this.disposed) return false;
    await this.discardProposal(id);
    this.appliedHost.setFileAccess(source.fileAccess);
    this.appliedHost.setActions(source.actions);
    await this.appliedHost.setSchema(source.schema, source.search);
    return true;
  }

  async updateAppliedSource(source: PreviewSource) {
    if (this.disposed) return;
    this.appliedHost.setFileAccess(source.fileAccess);
    this.appliedHost.setActions(source.actions);
    await this.appliedHost.setSchema(source.schema, source.search);
  }

  retain() {
    this.disposalGeneration += 1;
    return () => {
      const generation = ++this.disposalGeneration;
      queueMicrotask(() => {
        if (generation === this.disposalGeneration) void this.dispose();
      });
    };
  }

  async dispose() {
    if (this.disposed) return;
    this.disposed = true;
    await this.discardProposal();
    await this.appliedHost.dispose();
  }
}
