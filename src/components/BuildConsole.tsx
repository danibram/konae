import { useId, useLayoutEffect, useMemo, useRef, useState, type ComponentProps, type FormEvent, type ReactNode } from "react";
import type {
  ProjectBuildDiagnostic, ProjectBuildLogPage, ProjectBuildOutput, ProjectBuildRun, ProjectBuildState, ProjectDependencyEdit,
} from "../mcp/project-build";
import { Badge, Button, Dialog, Field, Input, Select } from "./ui";
import "./build-console.css";

type DependencyEdit = Pick<ProjectDependencyEdit, "root" | "package" | "version">;

export type BuildConsoleProps = {
  runs: ProjectBuildRun[];
  selectedId: string | null;
  currentDigest: string | null;
  error: string;
  busy: boolean;
  canStart: boolean;
  workerUnavailable?: boolean;
  initialSettings?: ReactNode;
  canReview?: boolean;
  canCancel: boolean;
  canEditDependencies: boolean;
  reviewedUrl?: string;
  dependencyFiles?: Record<string, string>;
  proposedDependencies?: Record<string, string>;
  onSelect: (buildId: string) => void;
  onStart: () => void;
  onCancel: (buildId: string) => void;
  onReview: (buildId: string) => void;
  onVisitReview: (buildId: string) => void;
  onReconnect: () => void;
  onReadLogPage?: (buildId: string, after: number, signal: AbortSignal) => Promise<ProjectBuildLogPage>;
  onReadSource: (buildId: string, path: string) => Promise<string>;
  onEditDependencies: (edit: DependencyEdit) => void;
  onApproveDependencies: (buildId: string) => void;
  onClose: () => void;
};

const statusLabel: Record<ProjectBuildState, string> = {
  queued: "Queued", running: "Running", succeeded: "Succeeded", failed: "Failed", cancelled: "Cancelled",
};
const statusTone = {
  queued: "neutral", running: "accent", succeeded: "success", failed: "danger", cancelled: "neutral",
} satisfies Record<ProjectBuildState, ComponentProps<typeof Badge>["tone"]>;

function BuildStatus({ run }: { run: ProjectBuildRun }) {
  const { state, result, cancelRequested } = run;
  if (cancelRequested && (state === "queued" || state === "running")) {
    return <Badge tone="warning">Cancellation requested</Badge>;
  }
  const reading = state !== "queued" && state !== "running" && !result;
  return <Badge tone={reading ? "neutral" : statusTone[state]}>{reading ? "Reading final events" : statusLabel[state]}</Badge>;
}

export function BuildConsole(props: BuildConsoleProps) {
  const { runs, selectedId, busy, error, canStart, canEditDependencies } = props;
  const selected = runs.find((run) => run.buildId === selectedId);
  return (
    <Dialog title="Build console" className="build-console" onClose={props.onClose}>
      <div className="build-console-toolbar">
        <Button variant="primary" disabled={!canStart || busy} onClick={props.onStart}>Build</Button>
        {selected && (selected.state === "queued" || selected.state === "running") && (
          <Button disabled={!props.canCancel || selected.cancelRequested || busy} onClick={() => props.onCancel(selected.buildId)}>Cancel build</Button>
        )}
      </div>
      {props.initialSettings}
      {(busy || error || props.workerUnavailable) && (
        <div className="build-console-notices">
          {busy && <p role="status">Waiting for the installation…</p>}
          {props.workerUnavailable && <p role="status">The installation build worker is unavailable.</p>}
          {error && <p role="alert">{visibleText(error)}</p>}
          {(props.workerUnavailable || error) && <Button size="sm" disabled={busy} onClick={props.onReconnect}>Reconnect</Button>}
        </div>
      )}
      <div className="build-console-workspace">
        <aside className="build-console-history" aria-label="Build history">
          <h3>Build history</h3>
          {runs.length === 0 && <p>No builds yet.</p>}
          {runs.length > 0 && <ul role="list">
            {runs.map((run) => (
              <li key={run.buildId}>
                <button type="button" aria-current={run.buildId === selectedId ? "true" : undefined} onClick={() => props.onSelect(run.buildId)}>
                  <span>{run.dependencyRoot ? "Dependency edit" : "Build"} <code>{run.buildId}</code></span>
                  <span>Candidate <code>{run.candidateDigest.slice(0, 12)}</code></span>
                  <BuildStatus run={run} />
                </button>
              </li>
            ))}
          </ul>}
        </aside>
        <div className="build-console-main">
          {selected
            ? <SelectedBuild key={selected.buildId} run={selected} consoleProps={props} />
            : <p className="build-console-empty">{runs.length ? "Select a build to see its output." : "Start a build to see its output here."}</p>}
          {canEditDependencies && <DependencyForm busy={busy} onEdit={props.onEditDependencies} />}
        </div>
      </div>
    </Dialog>
  );
}

function SelectedBuild({ run, consoleProps }: { run: ProjectBuildRun; consoleProps: BuildConsoleProps }) {
  const {
    currentDigest, busy, reviewedUrl, dependencyFiles, proposedDependencies, canEditDependencies,
    onReview, onVisitReview, onReadSource, onApproveDependencies,
  } = consoleProps;
  const { buildId, candidateDigest, inputDigest, result, phase } = run;
  const current = candidateDigest === currentDigest;
  const review = current && result?.buildRef ? destinationReviewLink(reviewedUrl) : undefined;
  const diagnostics = result?.diagnostics.length ? result.diagnostics : run.diagnostics;
  const changes = result?.dependencyDiff?.files ?? (result?.dependencyDiffDigest ? proposedDependencies : undefined);
  return (
    <>
      <section className="build-console-result" aria-label="Selected build">
        <div className="build-console-section-heading">
          <h3>{run.dependencyRoot ? "Dependency edit" : "Build"} <code>{buildId}</code></h3>
          <div role="status" className="build-console-status">
            <BuildStatus run={run} />
            {phase && !result && <span>{visibleText(phase)}</span>}
            {result && result.status !== "succeeded" && (
              <span>
                {visibleText(result.cause)}
                {result.exitCode !== undefined && ` · Exit code ${result.exitCode}`}
                {result.signal !== undefined && ` · Signal ${visibleText(String(result.signal))}`}
              </span>
            )}
          </div>
        </div>
        <dl className="build-console-digests">
          <dt>Candidate digest</dt><dd><code>{candidateDigest}</code></dd>
          <dt>Input digest</dt><dd><code>{inputDigest}</code></dd>
          {result?.artifactDigest && <><dt>Artifact digest</dt><dd><code>{result.artifactDigest}</code></dd></>}
        </dl>
        {currentDigest && !current && <p className="build-console-note">This build belongs to an earlier candidate.</p>}
        {result?.buildRef && (
          <div className="build-console-review">
            <Button disabled={busy || !current || consoleProps.canReview === false} onClick={() => onReview(buildId)}>Review</Button>
            {review && (
              <div>
                <a href={review.url} target="_blank" rel="noopener noreferrer"
                  onClick={() => onVisitReview(buildId)}
                  onAuxClick={(event) => { if (event.button === 1) onVisitReview(buildId); }}>
                  Open page and Functions in a new tab
                </a>
                <p>The destination review uses synthetic data and test actors.</p>
                {review.password && <dl className="build-console-digests">
                  <dt>Test account</dt><dd><code>review@example.invalid</code></dd>
                  <dt>Test password</dt><dd><code>{visibleText(review.password)}</code></dd>
                </dl>}
              </div>
            )}
            {current && reviewedUrl && !review && <p role="alert">The destination review URL is invalid.</p>}
          </div>
        )}
      </section>
      {diagnostics.length > 0 && <Diagnostics buildId={buildId} diagnostics={diagnostics} onReadSource={onReadSource} />}
      <BuildOutput run={run} onReadLogPage={consoleProps.onReadLogPage} />
      {result?.dependencyDiffDigest && !changes && <p role="status">Waiting for dependency changes.</p>}
      {changes && (
        <DependencyChanges files={changes} currentFiles={dependencyFiles}
          canApprove={current && canEditDependencies && !busy} onApprove={() => onApproveDependencies(buildId)} />
      )}
    </>
  );
}

function destinationReviewLink(value?: string) {
  if (!value) return undefined;
  try {
    const url = new URL(value);
    if ((url.protocol === "https:" || url.protocol === "http:") && !url.username && !url.password &&
      url.origin !== window.location.origin) {
      const password = new URLSearchParams(url.hash.slice(1)).get("reviewPassword");
      if (password) url.hash = "";
      return { url: url.href, password };
    }
  } catch {
    return undefined;
  }
}

function visibleText(text: string) {
  return text.replace(/\r\n/g, "\n").replace(
    /[\u0000-\u0008\u000b-\u001f\u007f-\u009f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/g,
    (character) => `\\u${character.charCodeAt(0).toString(16).padStart(4, "0")}`,
  );
}

function BuildOutput({ run, onReadLogPage }: { run: ProjectBuildRun; onReadLogPage: BuildConsoleProps["onReadLogPage"] }) {
  const viewport = useRef<HTMLDivElement>(null);
  const request = useRef<AbortController | null>(null);
  const [following, setFollowing] = useState(true);
  const [history, setHistory] = useState<{ page: ProjectBuildLogPage; starts: number[] }>();
  const [reading, setReading] = useState(false);
  const [error, setError] = useState("");
  const browsing = !!onReadLogPage && history;
  const { output, gaps, cursor } = browsing ? browsing.page : run;
  const lastOutput = output.at(-1)?.seq;
  const lastGap = gaps.at(-1)?.to;

  useLayoutEffect(() => () => request.current?.abort(), []);
  useLayoutEffect(() => {
    const node = viewport.current;
    if (node && !browsing && following) node.scrollTop = node.scrollHeight;
  }, [browsing, following, lastOutput, lastGap]);
  useLayoutEffect(() => {
    if (browsing && viewport.current) viewport.current.scrollTop = 0;
  }, [browsing]);

  async function read(starts: number[]) {
    if (!onReadLogPage) return;
    request.current?.abort();
    const controller = new AbortController();
    request.current = controller;
    setReading(true);
    setError("");
    try {
      const page = await onReadLogPage(run.buildId, starts.at(-1) ?? 0, controller.signal);
      if (!controller.signal.aborted) setHistory({ page, starts });
    } catch (cause) {
      if (!controller.signal.aborted) setError(cause instanceof Error ? cause.message : String(cause));
    } finally {
      if (!controller.signal.aborted) setReading(false);
    }
  }

  const entries = useMemo(() => outputEntries(output, gaps), [output, gaps]);

  return (
    <section className="build-console-output" aria-label="Build output">
      <div className="build-console-section-heading">
        <h3>Output</h3>
        {!browsing && <label className="build-console-follow">
          <input type="checkbox" checked={following} onChange={(event) => setFollowing(event.currentTarget.checked)} />
          Follow output
        </label>}
      </div>
      <div ref={viewport} className="build-console-log" role="region" aria-label="Build log" tabIndex={0}
        onScroll={(event) => {
          const { scrollHeight, scrollTop, clientHeight } = event.currentTarget;
          if (!browsing && scrollHeight - scrollTop - clientHeight > 16) setFollowing(false);
        }}>
        {entries.length === 0 && <p>{browsing ? "No console output on this page." : "No output received yet."}</p>}
        {entries.length > 0 && <ol role="list">
          {entries.map(({ seq, label, text }) => (
            <li key={seq}>
              <span className="build-console-stream" data-stream={label}>{label}</span>
              <code>{visibleText(text)}</code>
            </li>
          ))}
        </ol>}
      </div>
      <p className="build-console-note">
        {browsing ? `Showing log page through event ${cursor}.`
          : cursor > 0 ? `Showing recent output through event ${cursor}.` : "Waiting for build events."}
        {gaps.length > 0 && " Some events are no longer available."}
      </p>
      {onReadLogPage && cursor > 0 && <div className="build-console-toolbar">
        {browsing ? <>
          <Button size="sm" disabled={reading || browsing.starts.length < 2}
            onClick={() => void read(browsing.starts.slice(0, -1))}>Previous log page</Button>
          <Button size="sm" disabled={reading || cursor >= run.cursor}
            onClick={() => void read([...browsing.starts, cursor])}>Next log page</Button>
          <Button size="sm" onClick={() => {
            request.current?.abort();
            setReading(false);
            setError("");
            setHistory(undefined);
          }}>Back to live output</Button>
        </> : <Button size="sm" disabled={reading} onClick={() => void read([0])}>Browse output from start</Button>}
      </div>}
      {reading && <p role="status">Reading output…</p>}
      {error && <p role="alert">{visibleText(error)}</p>}
    </section>
  );
}

function outputEntries(output: ProjectBuildOutput[], gaps: ProjectBuildRun["gaps"]) {
  type Entry = Pick<ProjectBuildOutput, "seq" | "text"> & { label: ProjectBuildOutput["stream"] | "Gap" };
  const events: Entry[] = [
    ...output.map(({ seq, stream, text }) => ({ seq, label: stream, text })),
    ...gaps.map<Entry>(({ from, to }) => ({ seq: from, label: "Gap", text: `Events ${from} to ${to} are no longer available.` })),
  ];
  events.sort((a, b) => a.seq - b.seq);
  const entries: Entry[] = [];
  for (const event of events) {
    const last = entries.at(-1);
    if (last && last.label === event.label && event.label !== "Gap" && !last.text.endsWith("\n")) {
      last.text += event.text;
    } else {
      entries.push(event);
    }
  }
  return entries;
}

type SourceLocation = { path: string; line?: number; column?: number };
type SourceRead = SourceLocation & { requestId: number } & (
  { state: "loading" } | { state: "ready"; text: string } | { state: "failed"; error: string }
);

function sourceLocation({ path, line, column }: SourceLocation) {
  return [path, line, column].filter((part) => part !== undefined).join(":");
}

function Diagnostics({ buildId, diagnostics, onReadSource }: {
  buildId: string;
  diagnostics: ProjectBuildDiagnostic[];
  onReadSource: BuildConsoleProps["onReadSource"];
}) {
  const [source, setSource] = useState<SourceRead>();
  const request = useRef(0);
  const heading = useRef<HTMLHeadingElement>(null);
  const trigger = useRef<HTMLButtonElement>(null);
  const id = useId();
  const location = source && sourceLocation(source);
  const sourceRequest = source?.requestId;
  useLayoutEffect(() => { heading.current?.focus(); }, [sourceRequest]);

  async function read(location: SourceLocation, button: HTMLButtonElement) {
    const currentRequest = ++request.current;
    const snapshot = { ...location, requestId: currentRequest };
    trigger.current = button;
    setSource({ ...snapshot, state: "loading" });
    try {
      const text = await onReadSource(buildId, location.path);
      if (currentRequest === request.current) setSource({ ...snapshot, state: "ready", text });
    } catch (error) {
      if (currentRequest === request.current) {
        setSource({ ...snapshot, state: "failed", error: error instanceof Error ? error.message : String(error) });
      }
    }
  }

  return (
    <section className="build-console-diagnostics" aria-label="Build diagnostics">
      <h3>Diagnostics</h3>
      <ul role="list">
        {diagnostics.map(({ path, line, column, code, message, phase, severity }, index) => (
          <li key={`${code}-${index}`}>
            <p className="build-console-diagnostic-label">
              <Badge tone={severity === "error" ? "danger" : severity === "warning" ? "warning" : "neutral"}>{visibleText(severity)}</Badge>
              <code>{visibleText(code)}</code>
              <span>{visibleText(phase)}</span>
            </p>
            <p>{visibleText(message)}</p>
            {path && (
              <Button size="sm" aria-controls={id}
                aria-expanded={source !== undefined && location === sourceLocation({ path, line, column })}
                onClick={(event) => void read({ path, line, column }, event.currentTarget)}>
                View source <code>{sourceLocation({ path, line, column })}</code>
              </Button>
            )}
          </li>
        ))}
      </ul>
      <div id={id} hidden={!source}>
        {source && (
          <section className="build-console-source" aria-label="Source snapshot">
            <div className="build-console-section-heading">
              <h4 tabIndex={-1} ref={heading}><code>{location}</code></h4>
              <Button size="sm" onClick={() => {
                request.current++;
                setSource(undefined);
                trigger.current?.focus();
              }}>Close source</Button>
            </div>
            <p className="build-console-note">Source from build <code>{buildId}</code></p>
            {source.state === "loading" && <p role="status">Reading source snapshot…</p>}
            {source.state === "failed" && <p role="alert">{visibleText(source.error)}</p>}
            {source.state === "ready" && <SourceFile key={location} text={source.text} line={source.line} />}
          </section>
        )}
      </div>
    </section>
  );
}

function SourceFile({ text, line }: { text: string; line?: number }) {
  const viewport = useRef<HTMLPreElement>(null);
  const target = useRef<HTMLElement>(null);

  useLayoutEffect(() => {
    if (viewport.current && target.current) viewport.current.scrollTop = target.current.offsetTop - 16;
  }, [text, line]);

  const lines = visibleText(text).split("\n");
  const index = line === undefined ? -1 : line - 1;
  return (
    <pre ref={viewport} className="build-console-code" tabIndex={0} role="region" aria-label="Source file">
      <code>{index < 0 || index >= lines.length
        ? lines.join("\n")
        : <>
          {index > 0 && lines.slice(0, index).join("\n") + "\n"}
          <mark ref={target}>{lines[index] || " "}</mark>
          {index + 1 < lines.length && "\n" + lines.slice(index + 1).join("\n")}
        </>}
      </code>
    </pre>
  );
}

function DependencyForm({ busy, onEdit }: { busy: boolean; onEdit: BuildConsoleProps["onEditDependencies"] }) {
  function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (busy) return;
    const values = new FormData(event.currentTarget);
    const root = values.get("root");
    const name = values.get("package");
    const version = values.get("version");
    if ((root === "app" || root === "app/build") && typeof name === "string" && typeof version === "string") {
      onEdit({ root, package: name, version });
    }
  }

  return (
    <form className="build-console-dependencies" onSubmit={submit} aria-label="Edit dependencies">
      <h3>Edit dependencies</h3>
      <p>Request a package change and review the proposed manifest and lockfile before saving.</p>
      <div className="build-console-fields">
        <Field label="Dependency root">
          <Select name="root" disabled={busy}>
            <option value="app">App (app/)</option>
            <option value="app/build">Build recipe (app/build/)</option>
          </Select>
        </Field>
        <Field label="Public npm package">
          <Input name="package" required maxLength={214} placeholder="@scope/package" spellCheck={false} autoComplete="off"
            pattern="(?:@[a-z0-9][a-z0-9._\-]*/)?[a-z0-9][a-z0-9._\-]*" disabled={busy} />
        </Field>
        <Field label="Exact version" help="For example, 1.2.3">
          <Input name="version" required maxLength={128} placeholder="1.2.3" spellCheck={false} autoComplete="off"
            pattern="(?:0|[1-9][0-9]*)(?:\.(?:0|[1-9][0-9]*)){2}(?:-[0-9A-Za-z\-]+(?:\.[0-9A-Za-z\-]+)*)?(?:\+[0-9A-Za-z\-]+(?:\.[0-9A-Za-z\-]+)*)?" disabled={busy} />
        </Field>
      </div>
      <Button type="submit" disabled={busy}>Propose dependency changes</Button>
    </form>
  );
}

function DependencyChanges({ files, currentFiles, canApprove, onApprove }: {
  files: Record<string, string>;
  currentFiles?: Record<string, string>;
  canApprove: boolean;
  onApprove: () => void;
}) {
  const paths = Object.keys(files).sort();
  const changedPaths = paths.filter((path) => files[path] !== currentFiles?.[path]);
  return (
    <section className="build-console-dependencies" aria-label="Dependency changes">
      <h3>Proposed dependency changes</h3>
      {!currentFiles && <p>Current files are unavailable. Showing the proposed contents.</p>}
      {changedPaths.length === 0 && <p>The proposal makes no changes to the current files.</p>}
      {changedPaths.map((path) => (
        <DependencyFile key={path} path={path} previous={currentFiles?.[path]} proposed={files[path]} />
      ))}
      <Button disabled={!canApprove || changedPaths.length === 0} onClick={onApprove}>Approve dependency changes</Button>
    </section>
  );
}

function DependencyFile({ path, previous, proposed }: { path: string; previous?: string; proposed: string }) {
  const [open, setOpen] = useState(false);
  const before = previous?.split(/(?<=\n)/) ?? [];
  const after = proposed.split(/(?<=\n)/);
  let start = 0;
  let beforeEnd = before.length;
  let afterEnd = after.length;
  while (start < beforeEnd && start < afterEnd && before[start] === after[start]) start++;
  while (beforeEnd > start && afterEnd > start && before[beforeEnd - 1] === after[afterEnd - 1]) {
    beforeEnd--;
    afterEnd--;
  }

  return (
    <details className="build-console-diff" open={open}>
      <summary tabIndex={0} onClick={(event) => {
        event.preventDefault();
        setOpen((value) => !value);
      }}><code>{path}</code><span>+{afterEnd - start} / −{beforeEnd - start} lines</span></summary>
      {open && <pre className="build-console-code" role="region" aria-label={`Changes to ${path}`} tabIndex={0}>
        <code>
          {beforeEnd > start && <span className="build-console-removed">{visibleText(before.slice(start, beforeEnd).map((line) => "- " + line).join(""))}</span>}
          {afterEnd > start && <span className="build-console-added">{visibleText(after.slice(start, afterEnd).map((line) => "+ " + line).join(""))}</span>}
        </code>
      </pre>}
    </details>
  );
}
