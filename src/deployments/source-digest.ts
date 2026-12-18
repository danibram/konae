import { useEffect, useState } from "react";
import type { SourceFiles } from "../lib/source-files";
import type { MiniAppProject } from "../lib/types";
import { sourceDigest } from "./source-digest-identity";
export * from "./source-digest-identity";

const digests = new WeakMap<SourceFiles["files"], { encodings: SourceFiles["encodings"]; digest: Promise<string> }>();

export function cachedSourceDigest(source: SourceFiles): Promise<string> {
  const known = digests.get(source.files);
  if (known && known.encodings === source.encodings) return known.digest;
  const digest = sourceDigest(source);
  digests.set(source.files, { encodings: source.encodings, digest });
  return digest;
}

export function useSourceDigest(source: SourceFiles | null | undefined): string | null {
  const files = source?.files;
  const encodings = source?.encodings;
  const [known, setKnown] = useState<(SourceFiles & { digest: string }) | null>(null);
  useEffect(() => {
    if (!source || !files) return;
    let current = true;
    cachedSourceDigest(source).then((digest) => { if (current) setKnown({ files, encodings, digest }); }, () => {});
    return () => { current = false; };
  }, [files, encodings]);
  return files && known?.files === files && known.encodings === encodings ? known.digest : null;
}

export function useSourceDigests(projects: MiniAppProject[]): ReadonlyMap<string, string> {
  const [known, setKnown] = useState<ReadonlyMap<string, SourceFiles & { digest: string }>>(new Map());
  useEffect(() => {
    let current = true;
    const loaded = projects.filter((project) => !project.metadataOnly);
    void Promise.all(loaded.map(async (project) => [project.id, { files: project.files, encodings: project.encodings, digest: await cachedSourceDigest(project) }] as const))
      .then((entries) => { if (current) setKnown(new Map(entries)); }, () => {});
    return () => { current = false; };
  }, [projects]);
  const result = new Map<string, string>();
  for (const project of projects) {
    const entry = known.get(project.id);
    if (entry?.files === project.files && entry.encodings === project.encodings) result.set(project.id, entry.digest);
  }
  return result;
}
