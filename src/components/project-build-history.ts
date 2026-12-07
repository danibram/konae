import { ownerStorage } from "../deployments/deployed-changes";
import { restoreProjectBuild, type ProjectBuildRun } from "../mcp/project-build";

type Entry = { run: ProjectBuildRun; baseRevision: number };
type History = { entries: Entry[]; selectedId: string | null };
const limit = 12;

export class ProjectBuildHistory {
  private readonly clientStorage;
  private readonly storageKey;
  private history: History = { entries: [], selectedId: null };
  private readonly listeners = new Set<() => void>();
  private selection = 0;

  constructor(ownerId: string, readonly projectId: string, storage?: Storage) {
    this.clientStorage = ownerStorage(ownerId, storage);
    this.storageKey = `builds:v1:${projectId}`;
    try {
      const stored = JSON.parse(this.clientStorage.getItem(this.storageKey) ?? "null");
      if (!Array.isArray(stored?.entries)) return;
      const entries: Entry[] = [];
      for (const entry of stored.entries.slice(0, limit)) {
        const run = restoreProjectBuild(entry.run);
        if (run.projectId === projectId && Number.isSafeInteger(entry.baseRevision) && entry.baseRevision >= 0) entries.push({ run, baseRevision: entry.baseRevision });
      }
      this.history = { entries, selectedId: entries.find(({ run }) => run.buildId === stored.selectedId)?.run.buildId ?? entries[0]?.run.buildId ?? null };
    } catch { /* The server retains each job if browser storage is unavailable. */ }
  }

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => { this.listeners.delete(listener); };
  };
  snapshot = () => this.history;
  beginSelection() { return ++this.selection; }
  select(buildId: string) {
    this.get(buildId);
    this.beginSelection();
    this.save({ ...this.history, selectedId: buildId });
  }
  get(buildId: string) {
    const entry = this.history.entries.find(({ run }) => run.buildId === buildId);
    if (!entry) throw new Error("Open a build from this project's console.");
    return entry;
  }

  record(run: ProjectBuildRun, baseRevision: number, select?: number) {
    if (run.projectId !== this.projectId) throw new Error("The build belongs to another project.");
    const entries = [...this.history.entries];
    const index = entries.findIndex(entry => entry.run.buildId === run.buildId);
    if (index >= 0) {
      const previous = entries[index].run;
      if (previous.candidateDigest !== run.candidateDigest || previous.inputDigest !== run.inputDigest || entries[index].baseRevision !== baseRevision) throw new Error("Build identity changed during read-back.");
      if (previous.cursor > run.cursor || previous.result && !run.result) return;
      if (previous.state !== "queued" && run.state === "queued") run = { ...run, state: previous.state };
      if (previous.cancelRequested && !run.cancelRequested) run = { ...run, cancelRequested: true };
      entries[index] = { run, baseRevision };
    } else {
      entries.unshift({ run, baseRevision });
    }
    const selectedId = select !== undefined && select === this.selection ? run.buildId : this.history.selectedId;
    if (entries.length > limit) {
      const oldest = [...entries].reverse().find(entry => entry.run.buildId !== selectedId && entry.run.result);
      if (oldest) entries.splice(entries.indexOf(oldest), 1);
      else {
        const last = entries.at(-1)?.run.buildId === selectedId ? entries.length - 2 : entries.length - 1;
        entries.splice(last, 1);
      }
    }
    this.save({ entries, selectedId });
  }

  wasOpen() { return this.clientStorage.getItem(this.storageKey + ":open") === "yes"; }
  setOpen(open: boolean) {
    try { this.clientStorage.setItem(this.storageKey + ":open", open ? "yes" : "no"); } catch {}
  }

  requestId(key: string) {
    const storageKey = this.storageKey + ":admission";
    try {
      const previous = JSON.parse(this.clientStorage.getItem(storageKey) ?? "null");
      if (previous?.key === key && typeof previous.requestId === "string") return previous.requestId;
    } catch { /* A new admission can proceed without a stored request. */ }
    const requestId = crypto.randomUUID();
    try { this.clientStorage.setItem(storageKey, JSON.stringify({ key, requestId })); } catch {}
    return requestId;
  }
  admitted(requestId: string) {
    const key = this.storageKey + ":admission";
    try {
      if (JSON.parse(this.clientStorage.getItem(key) ?? "null")?.requestId === requestId) this.clientStorage.removeItem(key);
    } catch {}
  }

  private save(history: History) {
    this.history = history;
    for (const listener of this.listeners) listener();
    try { this.clientStorage.setItem(this.storageKey, JSON.stringify(history)); } catch {
      try {
        const entries = history.entries.map(({ run, baseRevision }) => ({
          run: { ...run, output: [], diagnostics: [], result: null, cursor: 0, gaps: [] }, baseRevision,
        }));
        this.clientStorage.setItem(this.storageKey, JSON.stringify({ entries, selectedId: history.selectedId }));
      } catch {}
    }
  }
}
