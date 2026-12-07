import { useEffect, useState } from "react";
import { createRoot } from "react-dom/client";
import { BuildConsole, type BuildConsoleProps } from "../../src/components/BuildConsole";
import type { ProjectBuildDiagnostic, ProjectBuildRun } from "../../src/mcp/project-build";
import "../../src/styles.css";
import "../../src/design-system.css";

const previous = "a".repeat(64);
const current = "b".repeat(64);
const inputDigest = "c".repeat(64);
const artifactDigest = "d".repeat(64);
const dangerousText = '<img src=x onerror="window.outputExecuted=true">\u001b[31m\u202e';
const diagnostics: ProjectBuildDiagnostic[] = [
  { path: "functions/ping.ts", line: 42, column: 7, phase: "functions", severity: "error", code: "TS2322", message: "Expected a number." },
];
const packagePath = "build/package.json";
const lockPath = "build/package-lock.json";
const manifest = '{\n  "dependencies": { "paint": "1.0.0" }\n}\n';
const nextManifest = manifest.replace("1.0.0", "2.0.0");
const lock = '{\n  "version": "1.0.0"\n}\n';
const nextLock = lock.replace("1.0.0", "2.0.0");

function baseRun(buildId: string, candidateDigest = current): ProjectBuildRun {
  return {
    projectId: "test", buildId, candidateDigest, inputDigest,
    cursor: 0, state: "running", cancelRequested: false, phase: "functions", output: [], diagnostics: [], gaps: [], result: null,
  };
}

function failedRun(buildId: string, candidateDigest = current): ProjectBuildRun {
  const run = baseRun(buildId, candidateDigest);
  return {
    ...run, state: "failed", cursor: 3, diagnostics,
    result: { buildId, candidateDigest, inputDigest, status: "failed", lastSeq: 3, cause: "build_failed", exitCode: 1, diagnostics },
  };
}

function successfulRun(buildId: string, candidateDigest = current): ProjectBuildRun {
  const run = baseRun(buildId, candidateDigest);
  return {
    ...run, state: "succeeded", cursor: 3,
    result: { buildId, candidateDigest, inputDigest, status: "succeeded", lastSeq: 3, cause: "complete", diagnostics: [], buildRef: "build-ref", artifactDigest },
  };
}

function initialRuns(): ProjectBuildRun[] {
  return [
    { ...baseRun("build-current"), cursor: 31, gaps: [{ from: 1, to: 5 }],
      output: Array.from({ length: 26 }, (_, index) => ({
        seq: index + 6, stream: index % 2 ? "stdout" : "stderr", text: index === 0 ? dangerousText : `Output ${index}\n`,
      })) },
    failedRun("build-failed"), failedRun("build-older", previous), successfulRun("build-verified"),
    {
      ...baseRun("dependency-edit"), dependencyRoot: "app/build", cursor: 3, state: "succeeded",
      result: {
        buildId: "dependency-edit", candidateDigest: current, inputDigest, status: "succeeded", lastSeq: 3, cause: "complete", diagnostics: [],
        dependencyDiffDigest: "e".repeat(64),
      },
    },
  ];
}

function sourceFile(buildId: string): string {
  return Array.from({ length: 75 }, (_, index) => (
    index === 41 ? `export const ${buildId} = ${dangerousText}` : `// Snapshot line ${index + 1}`
  )).join("\n");
}

function Fixture() {
  const [open, setOpen] = useState(false);
  const [runs, setRuns] = useState(initialRuns);
  const [selectedId, setSelectedId] = useState<string | null>("build-current");
  const [error, setError] = useState("");
  const [review, setReview] = useState<{ buildId: string; url: string }>();
  const [permission, setPermission] = useState(true);
  const [proposed, setProposed] = useState(false);
  const [calls, setCalls] = useState<unknown[][]>([]);
  function record(...call: unknown[]) {
    setCalls((old) => [...old, call]);
  }
  useEffect(() => {
    const controller = new AbortController();
    const options = { signal: controller.signal };
    window.addEventListener("console:append", () => {
      setRuns((old) => old.map((run) => run.buildId === "build-current"
        ? { ...run, cursor: run.cursor + 1, output: [...run.output, {
          seq: run.cursor + 1, stream: "stdout", text: run.cursor === 31 ? "Event 32 continued by " : `event ${run.cursor + 1}\n`,
        }] }
        : run));
    }, options);
    window.addEventListener("console:late-terminal", () => {
      setRuns((old) => old.map((run) => run.buildId === "build-older" ? successfulRun(run.buildId, previous) : run));
    }, options);
    window.addEventListener("console:error", () => setError("Connection lost."), options);
    window.addEventListener("console:unsafe-url", () => setReview({ buildId: "build-verified", url: "javascript:void(0)" }), options);
    window.addEventListener("console:same-origin-url", () => {
      setReview({ buildId: "build-verified", url: new URL("/capsule", location.origin).href });
    }, options);
    window.addEventListener("console:permissions", () => setPermission(false), options);
    window.addEventListener("console:dependency-diff", () => setProposed(true), options);
    return () => controller.abort();
  }, []);
  const props: BuildConsoleProps = {
    runs, selectedId, currentDigest: current, busy: false, error,
    canStart: permission, canCancel: permission, canEditDependencies: permission,
    reviewedUrl: review?.buildId === selectedId ? review.url : undefined,
    dependencyFiles: { [packagePath]: manifest, [lockPath]: lock },
    proposedDependencies: proposed && selectedId === "dependency-edit" ? { [packagePath]: nextManifest, [lockPath]: nextLock } : undefined,
    onSelect: setSelectedId,
    onStart: () => record("build"),
    onCancel: (id) => record("cancel", id),
    onReview: (id) => {
      record("review", id);
      setReview({ buildId: id, url: "http://review.test/capsule" });
    },
    onVisitReview: (id) => record("visit", id),
    onReadLogPage: async (id, after) => {
      record("log", id, after);
      return after === 0
        ? { cursor: 15, gaps: [{ from: 1, to: 5 }], output: [{ seq: 6, stream: "stderr", text: "Compiler startup\n" }] }
        : { cursor: 31, gaps: [], output: [{ seq: 16, stream: "stdout", text: "Compiler finished\n" }] };
    },
    onReadSource: async (id, path) => {
      record("source", id, path);
      if (id === "build-failed") {
        await new Promise<void>((resolve) => window.addEventListener("console:release-source", () => resolve(), { once: true }));
        record("source returned", id);
      }
      return sourceFile(id);
    },
    onEditDependencies: (edit) => record("edit", edit),
    onApproveDependencies: (id) => record("approve", id),
    onReconnect: () => { record("reconnect"); setError(""); },
    onClose: () => setOpen(false),
  };
  return <main data-ds="clean">
    <button onClick={() => setOpen(true)}>Open console</button>
    <output aria-label="Actions sent">{JSON.stringify(calls)}</output>
    {open && <BuildConsole {...props} />}
  </main>;
}

const root = document.getElementById("root");
if (root) createRoot(root).render(<Fixture />);
