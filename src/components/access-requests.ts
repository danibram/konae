import { useState } from "react";
import { McpError } from "../mcp/client";
import { moduleRefusal } from "./module-needs";

export function message(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}

export function signedOut(cause: unknown) {
  return cause instanceof McpError && cause.status === 401;
}

export function observeRequest<T>(
  request: Promise<T>, onRead: (value: T) => void, onError: (cause: unknown) => void, onSettled?: () => void,
) {
  let current = true;
  const observed = request.then(
    value => { if (current) onRead(value); }, cause => { if (current) onError(cause); });
  if (onSettled) void observed.finally(() => { if (current) onSettled(); });
  return () => { current = false; };
}

export function useAccessAction(onSignedOut: () => void, setError: (message: string) => void) {
  const [busy, setBusy] = useState(false);
  const run = async (action: () => Promise<unknown>) => {
    setBusy(true);
    setError("");
    try {
      await action();
    } catch (cause) {
      if (signedOut(cause)) onSignedOut();
      setError(moduleRefusal(cause) ?? message(cause));
    } finally {
      setBusy(false);
    }
  };
  return { busy, run };
}
