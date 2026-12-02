import type { AgentKeyStore, ProviderId } from "./contracts";

const keyNamespace = "konae:agent-key:";

export type KeyStorage = Pick<Storage, "getItem" | "setItem" | "removeItem">;

export function agentKeyName(provider: ProviderId) {
  return `${keyNamespace}${provider}`;
}

export function createAgentKeyStore(storage?: KeyStorage, ownerId?: string): AgentKeyStore {
  const keyName = (provider: ProviderId) => ownerId ? `${keyNamespace}owner:${encodeURIComponent(ownerId)}:${provider}` : agentKeyName(provider);
  return {
    getKey(provider) {
      const stored = read(storage, keyName(provider));
      return stored && stored.length > 0 ? stored : null;
    },
    setKey(provider, key) {
      const trimmed = key.trim();
      write(storage, keyName(provider), trimmed.length > 0 ? trimmed : null);
    },
    clearKey(provider) {
      write(storage, keyName(provider), null);
    },
  };
}

export function emptyAgentKeyStore(): AgentKeyStore {
  return { getKey: () => null, setKey: () => {}, clearKey: () => {} };
}

function read(storage: KeyStorage | undefined, name: string) {
  try {
    return (storage === undefined ? localStorage : storage).getItem(name)?.trim() ?? null;
  } catch {
    return null;
  }
}

function write(storage: KeyStorage | undefined, name: string, value: string | null) {
  try {
    const store = storage === undefined ? localStorage : storage;
    if (value === null) store.removeItem(name);
    else store.setItem(name, value);
  } catch {
    return;
  }
}
