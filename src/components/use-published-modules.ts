import { useCallback, useEffect, useState } from "react";
import { isModuleChanged, readModules, type ModuleRead } from "../deployments/client";
import { moduleRefusal } from "./module-needs";
import { message, observeRequest, signedOut } from "./access-requests";

export type PublishedModules = {
  view: ModuleRead | null;
  error: string;
  busy: string;
  accept: (view: ModuleRead) => void;
  reload: () => void;
  write: (key: string, work: (accept: (view: ModuleRead) => void) => Promise<void>) => Promise<unknown>;
};

const CHANGED_ELSEWHERE = "This changed somewhere else. The current state is shown now, so check it and try again.";

export function usePublishedModules(deploymentId: string | undefined, revision: string, onSignedOut: () => void): PublishedModules {
  const [read, setRead] = useState<{ id: string; view: ModuleRead } | null>(null);
  const [error, setError] = useState("");
  const [busy, setBusy] = useState("");
  const [attempt, setAttempt] = useState(0);
  useEffect(() => {
    if (!deploymentId) return;
    setError("");
    return observeRequest(readModules(deploymentId), (view) => setRead({ id: deploymentId, view }), (cause) => {
      if (signedOut(cause)) onSignedOut();
      setError(message(cause));
    });
  }, [deploymentId, revision, attempt, onSignedOut]);
  const accept = useCallback((view: ModuleRead) => { if (deploymentId) setRead({ id: deploymentId, view }); }, [deploymentId]);
  const reload = useCallback(() => setAttempt((count) => count + 1), []);
  const write = async (key: string, work: (accept: (view: ModuleRead) => void) => Promise<void>) => {
    setBusy(key);
    try {
      await work(accept);
      return undefined;
    } catch (cause) {
      if (signedOut(cause)) onSignedOut();
      else if (deploymentId) await readModules(deploymentId).then(accept, () => {});
      return cause;
    } finally {
      setBusy("");
    }
  };
  return { view: read && read.id === deploymentId ? read.view : null, error, busy, accept, reload, write };
}

export function useModuleWrite(modules: PublishedModules, key: string, module = key) {
  const [result, setResult] = useState<{ error?: string; notice?: string; cause?: unknown }>({});
  const run = async (work: (accept: (view: ModuleRead) => void) => Promise<string>) => {
    if (modules.busy) return false;
    setResult({});
    let notice = "";
    const cause = await modules.write(key, async (accept) => { notice = await work(accept); });
    setResult(cause === undefined ? { notice } : { error: isModuleChanged(cause) ? CHANGED_ELSEWHERE : moduleRefusal(cause, module, modules.view?.modules[module]?.state) ?? message(cause), cause });
    return cause === undefined;
  };
  const clear = useCallback(() => setResult({}), []);
  return { ...result, saving: modules.busy === key, disabled: modules.busy !== "", run, clear };
}
