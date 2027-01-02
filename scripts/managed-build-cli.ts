import { isMcpTransportError, McpError } from "../src/mcp/client";
import {
  cancelProjectBuild, ProjectBuildAdmissionUnknown, ProjectBuildReadError, readProjectBuild, readProjectBuildArtifacts, startProjectBuild,
  type ProjectBuildClient, type ProjectBuildEvents, type ProjectBuildRun,
} from "../src/mcp/project-build";
import { BuildConsole, terminalText } from "./guest-console";
import { resolveBuildRecipe } from "./build-recipe";
import { requirePortableTypeConfig } from "./portable-type-config";
import { assetBundle } from "./project-assets";
import { readManagedCandidate } from "./managed-release";

type Session = {
  ownerId: string;
  projectIds: string[];
  managedBuilds: boolean;
  buildWorkerAvailable: boolean;
  can: { read?: boolean; write?: boolean; projectBuild?: boolean; projectBuildRead?: boolean };
};

function buildOutput(jsonl: boolean) {
  let seq = 0;
  let terminal: Readonly<Record<string, unknown>> | undefined;
  const printEvent = (event: Readonly<Record<string, unknown>>) => process.stdout.write(JSON.stringify(event) + "\n");
  const onEvents: ProjectBuildEvents = events => {
    for (const event of events) {
      if (typeof event.seq !== "number" || event.seq <= seq) continue;
      if (event.seq > seq + 1) process.stderr.write(`Build console events ${seq + 1} through ${event.seq - 1} expired.\n`);
      seq = event.seq;
      if (event.kind === "result") {
        terminal = event;
      } else if (jsonl) {
        printEvent(event);
      } else if (event.kind === "output" && (event.stream === "stdout" || event.stream === "stderr") && typeof event.text === "string") {
        process[event.stream].write(terminalText(event.text));
      } else if (event.kind === "diagnostic" && typeof event.message === "string") {
        const location = typeof event.path === "string" && typeof event.line === "number"
          ? `${event.path}:${event.line}${typeof event.column === "number" ? `:${event.column}` : ""} ` : "";
        process.stderr.write(terminalText(location + event.message) + "\n");
      }
    }
  };
  return {
    onEvents,
    finish(run: ProjectBuildRun) {
      if (!terminal || terminal.seq !== run.result?.lastSeq) throw Error("The build finished without its verified terminal event.");
      if (jsonl) {
        printEvent(terminal);
      } else if (run.result?.status === "succeeded") {
        console.log(`Build reference ${run.result.buildRef}\nCandidate SHA-256 ${run.candidateDigest}\nArtifact SHA-256 ${run.result.artifactDigest}`);
      } else {
        console.error(`Build ${run.buildId} ended with ${run.result?.cause}.`);
      }
    } };
}

function transient(error: unknown) {
  return isMcpTransportError(error) || error instanceof McpError && error.status !== undefined && error.status >= 500;
}

export async function buildRemote({ root, installation, client, jsonl }: { root: string; installation: string; client: ProjectBuildClient; jsonl: boolean }) {
  const interruption = new AbortController();
  const interrupt = () => interruption.abort("SIGINT");
  const terminate = () => interruption.abort("SIGTERM");
  process.on("SIGINT", interrupt);
  process.on("SIGTERM", terminate);
  const output = buildOutput(jsonl);
  let run: ProjectBuildRun | undefined;
  let requestId: string | undefined;
  try {
    const session = await client.call<Session>("session_inspect", {}, interruption.signal);
    if (!session.ownerId || !session.can?.read || !session.can.projectBuild || !session.can.projectBuildRead) {
      throw Error("Build on the installation with read and either write or publish access.");
    }
    if (!session.managedBuilds || !session.buildWorkerAvailable) throw Error("Managed builds are unavailable on this installation.");
    const { candidate, assets, publishedAssets } = await readManagedCandidate(root, client, undefined, session.ownerId, {
      uploadAssets: true, allowCreate: session.can.write === true && session.projectIds.length === 0,
      signal: interruption.signal,
      installation, async checkSources(source) { await resolveBuildRecipe(root, source, { allowLegacy: false });
        await requirePortableTypeConfig(root, source);
      } });
    interruption.signal.throwIfAborted();
    requestId = crypto.randomUUID();
    try {
      run = await startProjectBuild(client, {
        projectId: candidate.projectId, baseRevision: candidate.baseRevision,
        candidateDigest: candidate.candidateDigest, requestId, snapshot: candidate.project, assets: await assetBundle(assets, publishedAssets),
      }, interruption.signal, output.onEvents, { settleOnInterrupt: true });
    } catch (error) {
      if (!(error instanceof ProjectBuildReadError)) throw error;
      run = error.run;
      if (!transient(error.cause)) throw error;
    }
    let readBeforeCancel = false;
    let failures = 0;
    while (!run.result) {
      const deadline = AbortSignal.timeout(30_000);
      const interrupted = interruption.signal.aborted;
      const signal = interrupted ? deadline : AbortSignal.any([deadline, interruption.signal]);
      const recovering = readBeforeCancel;
      try {
        if (interrupted && !recovering && !run.cancelRequested && (run.state === "queued" || run.state === "running")) {
          readBeforeCancel = true;
          run = await cancelProjectBuild(client, run, signal, output.onEvents);
        } else {
          run = await readProjectBuild(client, run, { waitMs: recovering ? 0 : 15_000, signal, onEvents: output.onEvents });
        }
        readBeforeCancel = false;
        if (!recovering || run.cancelRequested || run.result) failures = 0;
      } catch (error) {
        if (!interrupted && signal.aborted && signal.reason === interruption.signal.reason) continue;
        if (error instanceof ProjectBuildReadError) run = error.run;
        const cause = error instanceof ProjectBuildReadError ? error.cause : error;
        if (!transient(cause) || ++failures > 3) throw error;
        await Bun.sleep(200 * failures);
      }
    }
    if (run.result.status === "succeeded") {
      if (!run.result.buildRef) throw Error("The build returned no production artifact reference.");
      await readProjectBuildArtifacts(client, run, AbortSignal.timeout(60_000));
    }
    output.finish(run);
    process.exitCode = run.result.status === "cancelled" ? 130 : run.result.status === "succeeded" ? 0 : 1;
  } catch (error) {
    const message = error instanceof Error ? error.message : String(error);
    process.exitCode = interruption.signal.aborted ? 130 : 1;
    if (run) {
      console.error(terminalText(`Could not verify build ${run.buildId} for ${run.projectId} at cursor ${run.cursor}. ${message}`));
      return;
    }
    if (error instanceof ProjectBuildAdmissionUnknown) {
      console.error(terminalText(message));
      return;
    }
    const admission = new BuildConsole(jsonl);
    const cancelled = interruption.signal.aborted;
    admission.diagnostic(requestId ? `Build request ${requestId}. ${message}` : message);
    admission.result({ status: cancelled ? "cancelled" : "failed", cause: cancelled ? "cancelled" : "admission", exitCode: process.exitCode });
  } finally {
    process.off("SIGINT", interrupt);
    process.off("SIGTERM", terminate);
  }
}
