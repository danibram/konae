import { useEffect, useState } from "react";
import { useLoadingHold } from "./loading-hold";
import { message, signedOut } from "./access-requests";

export function useAccessList<List>(read: () => Promise<List>, onSignedOut: () => void, refresh = 0, onRead?: (list: List) => void) {
  const [list, setList] = useState<List | null>(null);
  const [error, setError] = useState("");
  const [revision, setRevision] = useState(0);
  const pending = useLoadingHold(!list);

  useEffect(() => {
    let current = true;
    read().then((answer) => {
      if (!current) return;
      setList(answer);
      setError("");
      onRead?.(answer);
    }, (cause) => {
      if (!current) return;
      if (signedOut(cause)) onSignedOut();
      setError(message(cause));
    });
    return () => { current = false; };
  }, [read, onSignedOut, refresh, revision, onRead]);

  return { list, setList, pending, error, setError, reload: () => setRevision((value) => value + 1) };
}
