import { useCallback, useEffect, useRef, useState } from "react";
import { isSettingChanged } from "../deployments/client";
import { useLoadingHold } from "./loading-hold";
import { isSignedOutError } from "./owner-session";

export function usePublishedSetting<State>(
  deploymentId: string | undefined,
  read: (id: string) => Promise<State>,
  onSignedOut: () => void,
  { onRead, holdWhileReading = false }: {
    onRead?: (state: State | null, source: "load" | "write") => void;
    holdWhileReading?: boolean;
  } = {},
) {
  const [state, setState] = useState<State | null>(null);
  const [reading, setReading] = useState(Boolean(deploymentId));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [reload, setReload] = useState(0);
  const errorRef = useRef<HTMLParagraphElement>(null);
  const alive = useRef(true);
  const accept = useCallback((value: State | null, source: "load" | "write") => {
    setState(value);
    onRead?.(value, source);
  }, [onRead]);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  useEffect(() => { if (error) errorRef.current?.focus(); }, [error]);
  useEffect(() => {
    if (!deploymentId) return;
    let current = true;
    setReading(true);
    setError("");
    read(deploymentId).then(value => {
      if (current) accept(value, "load");
    }, cause => {
      if (!current) return;
      setError(cause instanceof Error ? cause.message : String(cause));
      if (isSignedOutError(cause)) onSignedOut();
    }).finally(() => { if (current) setReading(false); });
    return () => { current = false; };
  }, [deploymentId, reload, onSignedOut, read, accept]);

  const save = async <Written>(
    write: () => Promise<Written>,
    readback?: {
      prepare?: (observed: State, written: Written) => State;
      confirm?: (observed: State, written: Written) => void;
      handleRefusal?: (cause: unknown) => boolean;
    },
  ) => {
    if (!deploymentId || busy) return;
    setBusy(true);
    setError("");
    let awaitingObservation = false;
    try {
      const written = await write();
      awaitingObservation = true;
      const observed = await read(deploymentId);
      if (!alive.current) return;
      const confirmed = readback?.prepare ? readback.prepare(observed, written) : observed;
      awaitingObservation = false;
      accept(confirmed, "write");
      readback?.confirm?.(observed, written);
    } catch (cause) {
      if (!alive.current) return;
      if (awaitingObservation) accept(null, "write");
      if (!readback?.handleRefusal?.(cause)) {
        if (isSettingChanged(cause)) {
          try {
            const observed = await read(deploymentId);
            if (alive.current) accept(observed, "write");
          } catch (readError) {
            if (alive.current) {
              accept(null, "write");
              if (isSignedOutError(readError)) onSignedOut();
            }
          }
        }
        setError(cause instanceof Error ? cause.message : String(cause));
      }
      if (isSignedOutError(cause)) onSignedOut();
    } finally { if (alive.current) setBusy(false); }
  };

  const pending = useLoadingHold(holdWhileReading ? reading : !state && !error);
  return { state, setState, busy, pending, error, errorRef, save, setError, retry: () => setReload(value => value + 1) };
}
