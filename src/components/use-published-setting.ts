import { useCallback, useEffect, useRef, useState } from "react";
import { isSettingChanged } from "../deployments/client";
import { useLoadingHold } from "./loading-hold";
import { isSignedOutError } from "./owner-session";

export function usePublishedSetting<State>(
  deploymentId: string,
  read: (id: string) => Promise<State>,
  onSignedOut: () => void,
  onRead?: (state: State) => void,
) {
  const [state, setState] = useState<State | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState("");
  const [reload, setReload] = useState(0);
  const errorRef = useRef<HTMLParagraphElement>(null);
  const alive = useRef(true);
  const accept = useCallback((value: State) => { setState(value); onRead?.(value); }, [onRead]);
  useEffect(() => { alive.current = true; return () => { alive.current = false; }; }, []);
  useEffect(() => { if (error) errorRef.current?.focus(); }, [error]);
  useEffect(() => {
    let current = true;
    setError("");
    read(deploymentId).then(value => {
      if (current) accept(value);
    }, cause => {
      if (!current) return;
      setError(cause instanceof Error ? cause.message : String(cause));
      if (isSignedOutError(cause)) onSignedOut();
    });
    return () => { current = false; };
  }, [deploymentId, reload, onSignedOut, read, accept]);

  const save = async (
    write: () => Promise<State>,
    readback?: {
      validate: (observed: State, written: State) => void;
      confirm: (observed: State, written: State) => void;
    },
  ) => {
    if (busy) return;
    setBusy(true);
    setError("");
    let awaitingObservation = false;
    try {
      const written = await write();
      awaitingObservation = true;
      const observed = await read(deploymentId);
      if (!alive.current) return;
      readback?.validate(observed, written);
      awaitingObservation = false;
      accept(observed);
      readback?.confirm(observed, written);
    } catch (cause) {
      if (!alive.current) return;
      if (awaitingObservation) setState(null);
      if (isSettingChanged(cause)) {
        try {
          const observed = await read(deploymentId);
          if (alive.current) accept(observed);
        } catch (readError) {
          if (alive.current) {
            setState(null);
            if (isSignedOutError(readError)) onSignedOut();
          }
        }
      }
      setError(cause instanceof Error ? cause.message : String(cause));
      if (isSignedOutError(cause)) onSignedOut();
    } finally { if (alive.current) setBusy(false); }
  };

  const pending = useLoadingHold(!state && !error);
  return { state, busy, pending, error, errorRef, save, setError, retry: () => setReload(value => value + 1) };
}
