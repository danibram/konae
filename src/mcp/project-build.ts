import { normalizeManifest } from "../deployments/manifest";
import { isRelativePath } from "../lib/relative-path";
import { boundedTail, byteOrder, carriedBytes } from "../lib/size";
import { checkSourceFiles, sourcePathHeld } from "../lib/source-rules";
import type { MiniAppProject } from "../lib/types";
import { checksum, decodeBase64, McpError, type McpClient, type Transfer } from "./client";

export type DependencyRoot = "app" | "app/build";
export type ProjectBuildIdentity = {
  projectId: string;
  buildId: string;
  candidateDigest: string;
  inputDigest: string;
  dependencyRoot?: DependencyRoot;
};

export type ProjectBuildClient = Pick<McpClient, "call" | "upload" | "download" | "cancel">;
type BuildCall = {
  call(name: string, args: object, signal?: AbortSignal): Promise<unknown>;
};

export type ProjectBuildOutput = { seq: number; stream: "stdout" | "stderr"; text: string };
export type ProjectBuildDiagnostic = {
  phase: string;
  severity: string;
  code: string;
  message: string;
  path?: string;
  line?: number;
  column?: number;
};
export type ProjectBuildStart = {
  projectId: string;
  baseRevision: number;
  candidateDigest: string;
  snapshot: MiniAppProject;
  assets?: Uint8Array;
  requestId: string;
};
export type ProjectDependencyEdit = {
  projectId: string;
  baseRevision: number;
  root: DependencyRoot;
  package: string;
  version: string;
  requestId: string;
};

function requireProtocol(condition: unknown, detail: string): asserts condition {
  if (!condition) throw new Error(`Invalid project build response. ${detail}`);
}

function record(value: unknown): Record<string, unknown> {
  requireProtocol(value !== null && typeof value === "object" && !Array.isArray(value), "Expected an object.");
  return value as Record<string, unknown>;
}

function text(value: unknown, name: string): string {
  requireProtocol(typeof value === "string" && value.trim().length > 0, `Missing ${name}.`);
  return value;
}

function integer(value: unknown, minimum: number, name: string): number {
  requireProtocol(typeof value === "number" && Number.isSafeInteger(value) && value >= minimum, `Invalid ${name}.`);
  return value;
}

function digest(value: unknown, name: string): string {
  requireProtocol(typeof value === "string" && /^[a-f0-9]{64}$/.test(value), `Invalid ${name}.`);
  return value;
}

function relativePath(value: unknown): string {
  const path = text(value, "path");
  requireProtocol(carriedBytes(path, false) <= 4096 && !/[:\x00-\x1f\x7f-\x9f]/.test(path)
    && isRelativePath(path), "Invalid relative path.");
  return path;
}

function diagnostic(raw: unknown): ProjectBuildDiagnostic {
  const value = record(raw);
  const { path } = value;
  requireProtocol(path == null || typeof path === "string" && sourcePathHeld(path), "Invalid diagnostic source path.");
  return {
    phase: text(value.phase, "phase"), severity: text(value.severity, "severity"),
    code: text(value.code, "code"), message: text(value.message, "message"),
    ...(path == null ? {} : { path }),
    ...(value.line == null ? {} : { line: integer(value.line, 1, "line") }),
...(value.column == null ? {} : { column: integer(value.column, 1, "column") }) };
}

function dependencyFiles(raw: unknown, root: DependencyRoot) {
  const files = record(record(raw).files);
  const prefix = root === "app" ? "" : "build/";
  const diff: Record<string, string> = {};
  for (const path of Object.keys(files).sort(byteOrder)) {
    const content = files[path];
    requireProtocol((path === prefix + "package.json" || path === prefix + "package-lock.json") && typeof content === "string", "Dependency edit contains an unexpected file.");
    diff[path] = content;
  }
  return { files: diff };
}

type Finished = "succeeded" | "failed" | "cancelled";
type DependencyDiff = { files: Record<string, string> };
export type ProjectBuildState = "queued" | "running" | Finished;
type TerminalFields = {
  buildId: string; inputDigest: string; candidateDigest: string; lastSeq: number;
  cause: string; diagnostics: ProjectBuildDiagnostic[]; exitCode?: number; signal?: string | number;
};
export type ProjectBuildResult = TerminalFields & (
  | { status: "failed" | "cancelled"; buildRef?: never; artifactDigest?: never; dependencyDiff?: never; dependencyDiffDigest?: never }
  | { status: "succeeded"; buildRef: string; artifactDigest: string; expiresAt?: number; dependencyDiff?: never; dependencyDiffDigest?: never }
  | { status: "succeeded"; dependencyDiff: DependencyDiff; buildRef?: never; artifactDigest?: never; dependencyDiffDigest?: never }
  | { status: "succeeded"; dependencyDiffDigest: string; buildRef?: never; artifactDigest?: never; dependencyDiff?: never }
);

const pendingResult = Symbol("pendingResult");
export type ProjectBuildRun = ProjectBuildIdentity & {
  cursor: number;
  state: ProjectBuildState;
  cancelRequested: boolean;
  phase: string | null;
  output: ProjectBuildOutput[];
  diagnostics: ProjectBuildDiagnostic[];
  gaps: { from: number; to: number }[];
  result: ProjectBuildResult | null;
  [pendingResult]?: ProjectBuildResult;
};

function buildState(value: unknown): ProjectBuildState {
  requireProtocol(value === "queued" || value === "running" || value === "succeeded" || value === "failed" || value === "cancelled", "Unknown build state.");
  return value;
}

function identity(raw: unknown): ProjectBuildIdentity {
  const value = record(raw);
  const dependencyRoot = value.dependencyRoot;
  requireProtocol(dependencyRoot === undefined || dependencyRoot === "app" || dependencyRoot === "app/build", "Invalid dependency root.");
  return {
    projectId: text(value.projectId, "projectId"), buildId: text(value.buildId, "buildId"),
    candidateDigest: digest(value.candidateDigest, "candidateDigest"), inputDigest: digest(value.inputDigest, "inputDigest"),
...(dependencyRoot ? { dependencyRoot } : {}) };
}

type BuildOperation =
  | { kind: "build"; mode: "production" }
  | { kind: "dependencies"; root: DependencyRoot; package: string; version: string };

function checkAdmissionContext(value: Record<string, unknown>, baseRevision: number, expected: BuildOperation) {
  const operation = record(value.operation);
  requireProtocol(
    value.baseRevision === baseRevision && Object.entries(expected).every(([key, data]) => operation[key] === data),
    "Admission returned a different base revision or operation.");
}

export function resumeProjectBuild(id: ProjectBuildIdentity, after = 0): ProjectBuildRun {
  return {
    ...identity(id), cursor: integer(after, 0, "cursor"), state: "queued", cancelRequested: false,
    phase: null, gaps: [], output: [], diagnostics: [], result: null };
}

function output(value: Record<string, unknown>, seq: number): ProjectBuildOutput {
  const { stream, text: chunk } = value;
  requireProtocol(stream === "stdout" || stream === "stderr", "Invalid output stream.");
  requireProtocol(typeof chunk === "string" && carriedBytes(chunk, false) <= 8192, "Invalid output chunk.");
  return { seq, stream, text: chunk };
}

function gap(raw: unknown) {
  const value = record(raw);
  const from = integer(value.from, 1, "lost.from");
  return { from, to: integer(value.to, from, "lost.to") };
}

const tailBytes = 16 * 1024;
const tailCount = 32;

function tail<T>(items: T[], size: (item: T) => number): T[] {
  return boundedTail(items, tailBytes, size, tailCount);
}
const outputSize = (item: ProjectBuildOutput) => carriedBytes(item.text, false);
const jsonSize = (item: unknown) => carriedBytes(JSON.stringify(item), false);

export function restoreProjectBuild(stored: unknown): ProjectBuildRun {
  const value = record(stored);
  const run = resumeProjectBuild(identity(value), integer(value.cursor, 0, "cursor"));
  requireProtocol(Array.isArray(value.output) && Array.isArray(value.diagnostics) && Array.isArray(value.gaps), "Invalid stored build summary.");
  requireProtocol([value.output, value.diagnostics, value.gaps].every(list => list.length <= tailCount), "Stored build summary is too large.");
  run.phase = value.phase === null ? null : phaseName(value.phase);
  let previous = 0;
  run.output = tail(value.output.map(raw => {
    const item = record(raw);
    const seq = integer(item.seq, previous + 1, "output sequence");
    requireProtocol(seq <= run.cursor, "Stored output exceeds its cursor.");
    previous = seq;
    return output(item, seq);
  }), outputSize);
  run.diagnostics = tail(value.diagnostics.map(diagnostic), jsonSize);
  previous = 0;
  run.gaps = value.gaps.map(raw => {
    const interval = gap(raw);
    requireProtocol(interval.from > previous && interval.to <= run.cursor, "Invalid stored truncation interval.");
    previous = interval.to;
    return interval;
  });
  return run;
}

function result(raw: unknown, run: ProjectBuildRun): ProjectBuildResult {
  const value = record(raw);
  requireProtocol(value.buildId === run.buildId && value.candidateDigest === run.candidateDigest && value.inputDigest === run.inputDigest, "Terminal identity mismatch.");
  const status = buildState(value.status);
  const { exitCode, signal } = value;
  requireProtocol(exitCode == null || typeof exitCode === "number" && Number.isSafeInteger(exitCode), "Invalid exitCode.");
  requireProtocol(signal == null || typeof signal === "string" || typeof signal === "number" && Number.isSafeInteger(signal), "Invalid signal.");
  const diagnostics = value.diagnostics ?? [];
  requireProtocol(Array.isArray(diagnostics) && diagnostics.length <= tailCount && jsonSize(value) <= tailBytes, "Invalid terminal size or diagnostics.");
  const base: TerminalFields = {
    buildId: run.buildId, inputDigest: run.inputDigest, candidateDigest: run.candidateDigest,
    lastSeq: integer(value.lastSeq, 1, "lastSeq"), cause: text(value.cause, "cause"),
    diagnostics: diagnostics.map(diagnostic),
...(exitCode == null ? {} : { exitCode }),...(signal == null ? {} : { signal }) };
  requireProtocol(value.v === 1 && value.kind === "result" && value.seq === base.lastSeq, "Invalid terminal version or sequence.");
  if (status === "failed" || status === "cancelled") {
    requireProtocol(value.buildRef == null && value.artifactDigest == null && value.dependencyDiff == null && value.dependencyDiffDigest == null, "Unsuccessful build contains an artifact or dependency diff.");
    return { ...base, status };
  }
  requireProtocol(status === "succeeded", "Invalid terminal status.");
  if (run.dependencyRoot) {
    requireProtocol(value.buildRef == null && value.artifactDigest == null, "Dependency edit contains build artifacts.");
    requireProtocol((value.dependencyDiff != null) !== (value.dependencyDiffDigest != null), "Expected one dependency diff payload.");
    if (value.dependencyDiffDigest != null) {
      return { ...base, status, dependencyDiffDigest: digest(value.dependencyDiffDigest, "dependencyDiffDigest") };
    }
    return { ...base, status, dependencyDiff: dependencyFiles(value.dependencyDiff, run.dependencyRoot) };
  }
  requireProtocol(value.dependencyDiff == null && value.dependencyDiffDigest == null, "Build contains a dependency edit.");
  return {
    ...base, status, buildRef: text(value.buildRef, "buildRef"), artifactDigest: digest(value.artifactDigest, "artifactDigest"),
...(value.expiresAt == null ? {} : { expiresAt: integer(value.expiresAt, 1, "expiresAt") }) };
}

function sameResult(a: ProjectBuildResult, b: ProjectBuildResult) {
  requireProtocol(JSON.stringify(a) === JSON.stringify(b), "Conflicting terminal results.");
}

function phaseName(value: unknown) {
  const phase = text(value, "phase");
  requireProtocol(carriedBytes(phase, false) <= 256, "Phase name is too large.");
  return phase;
}

function reduceProjectBuildPage(run: ProjectBuildRun, raw: unknown, after: number): ProjectBuildRun {
  const page = record(raw);
  requireProtocol(after <= run.cursor && after >= 0 && Number.isSafeInteger(after), "Invalid requested cursor.");
  requireProtocol(page.projectId === run.projectId && page.buildId === run.buildId &&
    page.candidateDigest === run.candidateDigest && page.inputDigest === run.inputDigest, "Page identity mismatch.");
  if (page.operation !== undefined) {
    const operation = record(page.operation);
    requireProtocol(run.dependencyRoot
      ? operation.kind === "dependencies" && operation.root === run.dependencyRoot
      : operation.kind === "build", "Page operation mismatch.");
  }
  const state = buildState(page.state);
  const next = integer(page.nextCursor, 0, "nextCursor");
  const first = integer(page.firstSeq, 1, "firstSeq");
  requireProtocol(Array.isArray(page.events) && page.events.length <= 128 && jsonSize(page.events) <= 64 * 1024, "Invalid event page size.");
  requireProtocol(typeof page.truncated === "boolean" && page.truncated === (page.lost != null), "Invalid truncation declaration.");
  const lost = page.truncated ? gap(page.lost) : null;
  requireProtocol(page.truncated === (first > after + 1), "Retention boundary disagrees with truncation.");
  if (lost) requireProtocol(lost.from === after + 1 && lost.to === first - 1 && page.events.length > 0, "Invalid lost interval.");
  const terminal = page.result == null ? null : result(page.result, run);
  const finished = state !== "running" && state !== "queued";
  requireProtocol(finished ? terminal?.status === state : !terminal, "Page state disagrees with its result.");
  const known = run.result ?? run[pendingResult];
  if (known && terminal) sameResult(known, terminal);
  const updated = { ...run, output: [...run.output], diagnostics: [...run.diagnostics], gaps: [...run.gaps] };
  let prev = Math.max(after, first - 1);
  for (const rawEvent of page.events) {
    const event = record(rawEvent);
    const seq = integer(event.seq, 1, "sequence");
    requireProtocol(event.v === 1 && event.buildId === run.buildId && event.candidateDigest === run.candidateDigest, "Event identity mismatch.");
    requireProtocol(seq === prev + 1, "Nonconsecutive event sequence.");
    if (seq > updated.cursor + 1) {
      requireProtocol(lost && lost.to === seq - 1, "Undeclared gap in build events.");
      updated.gaps.push({ from: updated.cursor + 1, to: lost.to });
    }
    prev = seq;
    const fresh = seq > updated.cursor;
    const lastSeq = terminal?.lastSeq ?? known?.lastSeq;
    if (lastSeq !== undefined) requireProtocol(seq <= lastSeq && (seq === lastSeq) === (event.kind === "result"), "Event conflicts with the terminal sequence.");
    switch (event.kind) {
      case "output": {
        const chunk = output(event, seq);
        if (fresh) updated.output.push(chunk);
        break;
      }
      case "phase": {
        const phase = phaseName(event.phase);
        if (fresh) updated.phase = phase;
        break;
      }
      case "diagnostic": {
        const detail = diagnostic(event);
        if (fresh) updated.diagnostics.push(detail);
        break;
      }
      case "result": {
        const final = result(event, run);
        requireProtocol(terminal !== null && seq === final.lastSeq, "Unexpected terminal event.");
        sameResult(final, terminal);
        updated.result = final;
        break;
      }
      default: throw new Error("Invalid project build response. Unknown event kind.");
    }
    if (fresh) updated.cursor = seq;
  }
  requireProtocol(next === prev, "Page cursor disagrees with its events.");
  if (terminal) {
    requireProtocol(updated.cursor <= terminal.lastSeq, "Cursor exceeds the terminal sequence.");
    requireProtocol(page.events.length > 0 || after === terminal.lastSeq, "Terminal build omitted pending events.");
    updated[pendingResult] = terminal;
  }
  if (next >= run.cursor && !(known && !terminal) && !(run.state === "running" && state === "queued")) updated.state = state;
  requireProtocol(page.cancelRequested === undefined || typeof page.cancelRequested === "boolean", "Invalid cancellation flag.");
  if (page.cancelRequested === true) updated.cancelRequested = true;
  return updated;
}

export function applyProjectBuildPage(run: ProjectBuildRun, raw: unknown, after = run.cursor): ProjectBuildRun {
  const updated = reduceProjectBuildPage(run, raw, after);
  updated.output = tail(updated.output, outputSize);
  updated.diagnostics = tail(updated.diagnostics, jsonSize);
  updated.gaps = updated.gaps.slice(-tailCount);
  return updated;
}

export class ProjectBuildReadError extends Error {
  constructor(readonly run: ProjectBuildRun, cause: unknown) {
    super(`Could not read build ${run.buildId}. ${cause instanceof Error ? cause.message : String(cause)}`, { cause });
  }
}

export class ProjectBuildAdmissionUnknown extends Error {
  constructor(requestId: string, cause: unknown) {
    super(`Could not verify admission of build request ${requestId}.`, { cause });
  }
}

async function recheckTerminal(client: BuildCall, run: ProjectBuildRun, signal?: AbortSignal) {
  const terminal = run[pendingResult];
  if (run.result || terminal?.lastSeq !== run.cursor) return run;
  const after = run.cursor - 1;
  const page = await client.call("project_build_read", { projectId: run.projectId, buildId: run.buildId, after, waitMs: 0 }, signal);
  const verified = applyProjectBuildPage(run, page, after);
  requireProtocol(verified.result, "Terminal event is missing on read-back.");
  return verified;
}

export type ProjectBuildEvents = (events: ReadonlyArray<Readonly<Record<string, unknown>>>) => void;

function emitBuildEvents(page: unknown, after: number, onEvents?: ProjectBuildEvents) {
  if (!onEvents) return;
  const events = record(page).events;
  requireProtocol(Array.isArray(events), "Expected verified build events.");
  const fresh = events.map(record).filter(event => integer(event.seq, 1, "sequence") > after);
  if (fresh.length) onEvents(fresh);
}

export async function readProjectBuild(client: BuildCall, run: ProjectBuildRun, options: { waitMs?: number; signal?: AbortSignal; onEvents?: ProjectBuildEvents } = {}) {
  const waitMs = integer(options.waitMs ?? 0, 0, "waitMs");
  requireProtocol(waitMs <= 15000, "waitMs exceeds 15000.");
  const page = await client.call("project_build_read", {
    projectId: run.projectId, buildId: run.buildId, after: run.cursor, waitMs }, options.signal);
  const observed = await recheckTerminal(client, applyProjectBuildPage(run, page), options.signal);
  emitBuildEvents(page, run.cursor, options.onEvents);
  return observed;
}

export type ProjectBuildLogPage = Pick<ProjectBuildRun, "cursor" | "gaps" | "output">;

export async function readProjectBuildLogPage(client: BuildCall, run: ProjectBuildIdentity, after: number, signal?: AbortSignal): Promise<ProjectBuildLogPage> {
  const history = resumeProjectBuild(run, after);
  const page = await client.call("project_build_read", { projectId: run.projectId, buildId: run.buildId, after, waitMs: 0 }, signal);
  const { cursor, gaps, output } = reduceProjectBuildPage(history, page, after);
  return { cursor, gaps, output };
}

type BuildLookup = { projectId: string; after?: number } & (
  { buildId: string; requestId?: never } | { requestId: string; buildId?: never }
);

export async function lookupProjectBuild(
  client: BuildCall, input: BuildLookup, signal?: AbortSignal,
): Promise<{ run: ProjectBuildRun; baseRevision: number }> {
  const { projectId, buildId, requestId } = input;
  const after = integer(input.after ?? 0, 0, "cursor");
  const selector = buildId ? { buildId } : { requestId: text(requestId, "requestId") };
  const page = record(await client.call("project_build_read", { projectId, ...selector, after, waitMs: 0 }, signal));
  const id = identity(page);
  requireProtocol(id.projectId === projectId && (!buildId || id.buildId === buildId), "Lookup returned another project or build.");
  const baseRevision = integer(page.baseRevision, 0, "baseRevision");
  const operation = record(page.operation);
  let dependencyRoot: DependencyRoot | undefined;
  if (operation.kind === "dependencies") {
    requireProtocol(operation.root === "app" || operation.root === "app/build", "Invalid dependency root.");
    text(operation.package, "package");
    text(operation.version, "version");
    dependencyRoot = operation.root;
  } else {
    requireProtocol(operation.kind === "build" && operation.mode === "production", "Invalid build operation.");
  }
  const run = applyProjectBuildPage(resumeProjectBuild({ ...id, dependencyRoot }, after), page);
  return { run: await recheckTerminal(client, run, signal), baseRevision };
}

function uncertain(error: unknown) {
  return !(error instanceof McpError && (error.toolFailure || error.status !== undefined && error.status < 500));
}

async function observe(client: BuildCall, run: ProjectBuildRun, signal?: AbortSignal, onEvents?: ProjectBuildEvents) {
  try {
    return await readProjectBuild(client, run, { signal, onEvents });
  } catch (error) {
    throw new ProjectBuildReadError(run, error);
  }
}

async function admit(
  client: BuildCall, tool: "project_build" | "project_dependencies_edit",
  args: { projectId: string; requestId: string; baseRevision: number }, operation: BuildOperation,
  candidateDigest: string | undefined, signal?: AbortSignal, onEvents?: ProjectBuildEvents, settleOnInterrupt = false,
) {
  const dependencyRoot = operation.kind === "dependencies" ? operation.root : undefined;
  const identify = (value: Record<string, unknown>) => {
    const id = identity(value);
    requireProtocol(id.projectId === args.projectId && (candidateDigest === undefined || id.candidateDigest === candidateDigest), "Admission returned a different candidate.");
    checkAdmissionContext(value, args.baseRevision, operation);
    return resumeProjectBuild({ ...id, dependencyRoot });
  };
  const requestSignal = () => settleOnInterrupt ? AbortSignal.timeout(30_000) : signal;
  const start = async () => {
    signal?.throwIfAborted();
    const value = record(await client.call(tool, args, requestSignal()));
    const run = identify(value);
    requireProtocol(value.cursor === 0, "Admission did not start at cursor zero.");
    run.state = buildState(value.state);
    return run;
  };
  const lookup = async () => {
    try {
      return await client.call("project_build_read", { projectId: args.projectId, requestId: args.requestId, after: 0, waitMs: 0 }, requestSignal());
    } catch (readError) {
      if (!(readError instanceof McpError && readError.toolFailure && readError.message === "Build not found or expired.")) throw readError;
    }
  };
  const recover = async (cause: unknown) => {
    let page: unknown;
    try {
      page = await lookup();
    } catch (error) {
      if (settleOnInterrupt) throw new ProjectBuildAdmissionUnknown(args.requestId, error);
      throw error;
    }
    if (page === undefined && settleOnInterrupt && signal?.aborted) {
      throw new ProjectBuildAdmissionUnknown(args.requestId, cause);
    }
    return page;
  };
  signal?.throwIfAborted();
  let run: ProjectBuildRun;
  let observed: ProjectBuildRun | undefined;
  let recoveredPage: unknown;
  try {
    run = await start();
  } catch (error) {
    if (!uncertain(error) || signal?.aborted && !settleOnInterrupt) throw error;
    recoveredPage = await recover(error);
    if (recoveredPage !== undefined) {
      const recovered = identify(record(recoveredPage));
      observed = applyProjectBuildPage(recovered, recoveredPage);
      if (settleOnInterrupt && signal?.aborted) return observe(client, recovered, requestSignal(), onEvents);
    }
    // A reply lost in transit might have been a conflict. Only the original admission checks every input bound to this key.
    try {
      run = await start();
    } catch (retryError) {
      if (!settleOnInterrupt || !uncertain(retryError)) throw retryError;
      const page = await recover(retryError);
      if (page === undefined) throw new ProjectBuildAdmissionUnknown(args.requestId, retryError);
      run = identify(record(page));
    }
  }
  if (observed) {
    requireProtocol(observed.buildId === run.buildId && observed.inputDigest === run.inputDigest && observed.candidateDigest === run.candidateDigest, "Admission disagrees with its request lookup.");
    emitBuildEvents(recoveredPage, 0, onEvents);
  }
  return observe(client, observed ?? run, requestSignal(), onEvents);
}

export async function startProjectBuild(
  client: BuildCall & Pick<ProjectBuildClient, "upload" | "cancel">, input: ProjectBuildStart,
  signal?: AbortSignal, onEvents?: ProjectBuildEvents, { settleOnInterrupt = false } = {},
) {
  const { projectId, baseRevision, candidateDigest, requestId, snapshot } = input;
  requireProtocol(snapshot.id === projectId, "Snapshot belongs to a different project.");
  digest(candidateDigest, "candidateDigest");
  integer(baseRevision, 0, "baseRevision");
  text(requestId, "requestId");
  const bytes = new TextEncoder().encode(JSON.stringify(snapshot));
  const sha256 = await checksum(bytes);
  signal?.throwIfAborted();
  let assetUpload: Transfer | undefined;
  const upload = await client.upload(bytes, projectId, undefined, signal);
  try {
    const status = record(await client.call("transfer_status", { transferId: upload.transferId }, signal));
    requireProtocol(status.transferId === upload.transferId && status.complete === true && status.size === bytes.length && status.sha256 === sha256, "Snapshot transfer read-back mismatch.");
    const operation: BuildOperation = { kind: "build", mode: "production" };
    if (input.assets) assetUpload = await client.upload(input.assets, projectId, "assets", signal);
    const args = { projectId, baseRevision, candidateDigest, requestId, mode: operation.mode, sourcesTransferId: upload.transferId,
      ...(assetUpload && { assetsTransferId: assetUpload.transferId }) };
    return await admit(client, "project_build", args, operation, candidateDigest, signal, onEvents, settleOnInterrupt);
  } finally {
    if (assetUpload) await client.cancel(assetUpload.transferId, AbortSignal.timeout(5_000)).catch(() => {});
    await client.cancel(upload.transferId, AbortSignal.timeout(5_000)).catch(() => {});
  }
}

export function editProjectDependencies(client: BuildCall, input: ProjectDependencyEdit, signal?: AbortSignal) {
  integer(input.baseRevision, 0, "baseRevision");
  text(input.requestId, "requestId");
  const { root, version, package: name } = input;
  return admit(client, "project_dependencies_edit", { ...input }, { kind: "dependencies", root, package: name, version }, undefined, signal);
}

export async function cancelProjectBuild(client: BuildCall, run: ProjectBuildRun, signal?: AbortSignal, onEvents?: ProjectBuildEvents) {
  const request = () => client.call("project_build_cancel", { projectId: run.projectId, buildId: run.buildId }, signal);
  let reply: unknown;
  try {
    reply = await request();
  } catch (error) {
    if (!uncertain(error) || signal?.aborted) throw error;
    run = await observe(client, run, signal, onEvents);
    if (run.cancelRequested || run[pendingResult]) return run;
    try {
      reply = await request();
    } catch (retryError) {
      throw new ProjectBuildReadError(run, retryError);
    }
  }
  const value = record(reply);
  requireProtocol(value.buildId === run.buildId, "Cancellation returned a different build.");
  buildState(value.state);
  const observed = await observe(client, run, signal, onEvents);
  if (!observed.cancelRequested && !observed[pendingResult]) {
    throw new ProjectBuildReadError(observed, new Error("Cancellation is missing on read-back."));
  }
  return observed;
}

export type ProjectBuildArtifacts = {
  artifactDigest: string;
  inventory: { path: string; size: number; sha256: string }[];
  files: Record<string, Uint8Array>;
};

function transferDescriptor(raw: unknown): Transfer {
  const value = record(raw);
  return {
    transferId: text(value.transferId, "transferId"), size: integer(value.size, 1, "transfer size"),
    sha256: digest(value.sha256, "transfer checksum"), chunkBytes: integer(value.chunkBytes, 1, "transfer chunkBytes"),
  };
}

type BuildDownloadClient = BuildCall & Pick<ProjectBuildClient, "download" | "cancel">;

async function downloadBuildTransfer(
  client: BuildDownloadClient, run: ProjectBuildRun, kind: "artifacts" | "dependencyDiff" | "sources", signal?: AbortSignal,
) {
  const raw = record(await client.call("project_build_read", {
    projectId: run.projectId, buildId: run.buildId, after: run.cursor, waitMs: 0, [kind]: true }, signal));
  const descriptor = record(kind === "artifacts" ? raw.transfer : kind === "sources" ? raw.sourcesTransfer : raw.dependencyDiffTransfer);
  const transferId = text(descriptor.transferId, "transferId");
  let transfer: Transfer;
  try {
    applyProjectBuildPage(run, raw);
    requireProtocol(kind === "sources" || raw.result != null, "Result is missing on transfer read-back.");
    transfer = transferDescriptor(descriptor);
  } catch (error) {
    await client.cancel(transferId).catch(() => {});
    throw error;
  }
  return client.download(transfer, signal);
}

function decodeDocument(bytes: Uint8Array): unknown {
  return JSON.parse(new TextDecoder("utf-8", { fatal: true }).decode(bytes));
}

export async function readProjectBuildSources(client: BuildDownloadClient, run: ProjectBuildRun, signal?: AbortSignal): Promise<MiniAppProject> {
  const value = record(decodeDocument(await downloadBuildTransfer(client, run, "sources", signal)));
  requireProtocol(value.id === run.projectId, "Source document belongs to a different project.");
  const { directories, slug } = value;
  requireProtocol(typeof slug === "string" && Array.isArray(directories), "Invalid source document metadata.");
  const manifest = record(value.manifest);
  requireProtocol(manifest.version === 1 && (manifest.visibility === "public" || manifest.visibility === "private"), "Invalid source document manifest.");
  const files: Record<string, string> = Object.create(null);
  for (const [path, content] of Object.entries(record(value.files))) {
    requireProtocol(typeof content === "string", "Invalid source file.");
    files[path] = content;
  }
  const encodings: Record<string, "base64"> = Object.create(null);
  for (const [path, encoding] of Object.entries(record(value.encodings ?? {}))) {
    requireProtocol(encoding === "base64" && Object.hasOwn(files, path), "Invalid source encoding.");
    encodings[path] = encoding;
  }
  const project = {
    ...value, id: run.projectId, name: text(value.name, "name"), slug, files,
    directories: directories.map((path: unknown) => {
      requireProtocol(typeof path === "string" && sourcePathHeld(path), "Invalid source directory.");
      return path;
    }),
    manifest: normalizeManifest(manifest), updatedAt: integer(value.updatedAt, 0, "updatedAt"),
...(value.encodings == null ? {} : { encodings }) };
  checkSourceFiles({ files, encodings });
  return project;
}

export async function readProjectDependencyDiff(client: BuildDownloadClient, run: ProjectBuildRun, signal?: AbortSignal): Promise<DependencyDiff> {
  requireProtocol(run.dependencyRoot && run.result?.status === "succeeded", "Build has no verified dependency edit.");
  if (run.result.dependencyDiff) return run.result.dependencyDiff;
  const expected = run.result.dependencyDiffDigest;
  requireProtocol(expected, "Build has no dependency diff digest.");
  const bytes = await downloadBuildTransfer(client, run, "dependencyDiff", signal);
  requireProtocol(await checksum(bytes) === expected, "Dependency diff digest mismatch.");
  return dependencyFiles(decodeDocument(bytes), run.dependencyRoot);
}

export async function readProjectBuildArtifacts(client: BuildDownloadClient, run: ProjectBuildRun, signal?: AbortSignal): Promise<ProjectBuildArtifacts> {
  const expected = run.result?.artifactDigest;
  requireProtocol(expected, "Build has no verified artifact result.");
  const bytes = await downloadBuildTransfer(client, run, "artifacts", signal);
  const bundle = record(decodeDocument(bytes));
  requireProtocol(bundle.artifactDigest === expected && Array.isArray(bundle.inventory), "Artifact inventory mismatch.");
  const encoded = record(bundle.files);
  const files: Record<string, Uint8Array> = {};
  const inventory: ProjectBuildArtifacts["inventory"] = [];
  let previous = "";
  for (const rawEntry of bundle.inventory) {
    signal?.throwIfAborted();
    const entry = record(rawEntry);
    const path = relativePath(entry.path);
    requireProtocol((path.startsWith("dist/") || path.startsWith("server/")) && byteOrder(previous, path) < 0, "Invalid artifact path or order.");
    previous = path;
    const size = integer(entry.size, 0, "artifact size");
    const sha256 = digest(entry.sha256, "artifact sha256");
    const data = encoded[path];
    requireProtocol(typeof data === "string", "Missing artifact bytes.");
    const contents = decodeBase64(data);
    requireProtocol(contents.length === size && await checksum(contents) === sha256, "Artifact bytes disagree with the inventory.");
    inventory.push({ path, sha256, size });
    files[path] = contents;
  }
  requireProtocol(Object.hasOwn(files, "dist/index.html") && Object.keys(encoded).length === inventory.length, "Missing entry point or unexpected artifact files.");
  requireProtocol(await checksum(new TextEncoder().encode(JSON.stringify(inventory))) === expected, "Artifact digest disagrees with the verified inventory.");
  return { artifactDigest: expected, inventory, files };
}
