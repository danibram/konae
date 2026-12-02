import { useCallback, useEffect, useRef, useState } from "react";
import { McpError } from "../mcp/client";

export type OwnerSession =
  | { state: "checking" }
  | { state: "signed-out" }
  | { state: "signed-in"; ownerId: string; email: string | null }
  | { state: "unavailable"; message: string };

const cacheOwnerKey = "konae:active-owner-cache";

export function clearOwnerCaches(ownerId: string, storage?: Pick<Storage, "length" | "key" | "removeItem">): void {
  const owner = encodeURIComponent(ownerId);
  const prefixes = [`konae:owner:${owner}:`, `konae:durable-recovery:${owner}:`, `konae:durable-executor:${owner}:`];
  try {
    const cache = storage === undefined ? localStorage : storage;
    for (let index = cache.length - 1; index >= 0; index--) {
      const key = cache.key(index);
      if (key && prefixes.some((prefix) => key.startsWith(prefix))) cache.removeItem(key);
    }
  } catch {
    return;
  }
}

function syncOwnerCaches(ownerId: string | null) {
  try {
    const previous = localStorage.getItem(cacheOwnerKey);
    if (previous && previous !== ownerId) clearOwnerCaches(previous);
    if (ownerId) localStorage.setItem(cacheOwnerKey, ownerId);
    else localStorage.removeItem(cacheOwnerKey);
  } catch { return; }
}

export function isSignedOutError(error: unknown): boolean {
  if (error instanceof McpError && error.status === 401) return true;
  return error instanceof Error && /sign in to use/i.test(error.message);
}

export async function checkOwnerSession(): Promise<OwnerSession> {
  try {
    const response = await fetch("/_konae/owner/session", { cache: "no-store", headers: { accept: "application/json" } });
    if (!response.ok) {
      const body = await response.json().catch(() => ({})) as { error?: string };
      return { state: "unavailable", message: body.error ?? `The platform answered ${response.status}.` };
    }
    const body = await response.json() as { signedIn?: boolean; ownerId?: string; displayName?: string | null };
    if (!body.signedIn || !body.ownerId) return { state: "signed-out" };
    return { state: "signed-in", ownerId: body.ownerId, email: body.displayName ?? null };
  } catch (error) {
    return { state: "unavailable", message: error instanceof Error ? error.message : String(error) };
  }
}

export function useOwnerSession(): [OwnerSession, () => void] {
  const [session, setSession] = useState<OwnerSession>({ state: "checking" });
  const lastCheck = useRef(0);
  const checkGeneration = useRef(0);
  const refresh = useCallback(() => {
    lastCheck.current = Date.now();
    const generation = ++checkGeneration.current;
    void checkOwnerSession().then((result) => {
      if (generation === checkGeneration.current) {
        if (result.state === "signed-in") syncOwnerCaches(result.ownerId);
        else if (result.state === "signed-out") syncOwnerCaches(null);
        setSession(result);
      }
    });
  }, []);

  useEffect(() => {
    refresh();
    const onFocus = () => {
      if (Date.now() - lastCheck.current > 5_000) refresh();
    };
    const onVisible = () => {
      if (document.visibilityState === "visible") onFocus();
    };
    window.addEventListener("focus", onFocus);
    document.addEventListener("visibilitychange", onVisible);
    return () => {
      checkGeneration.current++;
      window.removeEventListener("focus", onFocus);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [refresh]);

  return [session, refresh];
}

export function platformAccessHref(returnTo?: string): string {
  return returnTo ? `/_konae/owner/login?returnTo=${encodeURIComponent(returnTo)}` : "/_konae/owner/login";
}

export function ownerInitials(session: OwnerSession): string | null {
  if (session.state !== "signed-in" || !session.email) return null;
  const name = session.email.split("@")[0] ?? "";
  const parts = name.split(/[._-]+/).filter(Boolean);
  const letters = parts.length > 1 ? parts[0][0] + parts[1][0] : name.slice(0, 2);
  return letters.toUpperCase() || null;
}
