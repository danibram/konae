import { directoriesForFiles } from "../lib/project-files";
import { keptEncodings, textFiles, type SourceFiles } from "../lib/source-files";
import type { MiniAppProject, ProjectFile } from "../lib/types";
import type { AgentProposal, CapsuleFiles } from "./contracts";

export type ProposalMerge =
  | { ok: true; files: CapsuleFiles; changedFiles: ProjectFile[] }
  | { ok: false; reason: "unvalidated" | "empty" | "drifted" };

export function mergeProposal(current: SourceFiles, proposal: AgentProposal): ProposalMerge {
  if (!proposal.validation?.ok) return { ok: false, reason: "unvalidated" };
  if (proposal.changedFiles.length === 0) return { ok: false, reason: "empty" };

  const changed = new Set<ProjectFile>(proposal.changedFiles);
  const allFiles = new Set([...Object.keys(current.files), ...Object.keys(proposal.files)]);
  const drifted = [...allFiles].some(
    (file) => !changed.has(file) && (
      current.files[file] !== proposal.files[file] ||
      (proposal.encodings !== undefined && current.encodings?.[file] !== proposal.encodings[file])
    ),
  );
  if (drifted) return { ok: false, reason: "drifted" };

  const files = { ...current.files };
  for (const file of changed) {
    if (Object.hasOwn(proposal.files, file)) files[file] = proposal.files[file];
    else delete files[file];
  }
  return { ok: true, files, changedFiles: [...changed] };
}

export function applyProposal(project: MiniAppProject, proposal: AgentProposal, now = Date.now()): { project: MiniAppProject; changedFiles: ProjectFile[] } | null {
  const fullSnapshot = proposal.encodings !== undefined;
  const current = fullSnapshot ? project : { files: textFiles(project) };
  const merge = mergeProposal(current, proposal);
  if (!merge.ok) return null;
  const retainedBinaries = fullSnapshot ? undefined : keptEncodings(project.encodings, project.files, { replaced: merge.changedFiles });
  const files = { ...Object.fromEntries(Object.keys(retainedBinaries ?? {}).map((path) => [path, project.files[path]])), ...merge.files };
  const encodings = fullSnapshot ? keptEncodings(proposal.encodings, files) : retainedBinaries;
  return {
    project: {
      ...project,
      files,
      encodings,
      directories: [...new Set([...project.directories, ...directoriesForFiles(files)])].sort(),
      updatedAt: now,
    },
    changedFiles: merge.changedFiles,
  };
}
