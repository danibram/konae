import { useCallback, useSyncExternalStore } from "react";
import type { SettingsSection } from "./settings-sections";

const drafts = new Map<string, unknown>();
const listeners = new Set<() => void>();

const keepPage = (event: BeforeUnloadEvent) => event.preventDefault();

function write(key: string, value: unknown) {
  if (value === undefined) drafts.delete(key);
  else drafts.set(key, value);
  if (typeof window !== "undefined") {
    if (drafts.size) window.addEventListener("beforeunload", keepPage);
    else window.removeEventListener("beforeunload", keepPage);
  }
  for (const listener of listeners) listener();
}

function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}

export const hasSettingsDrafts = () => drafts.size > 0;

const draftKey = (projectId: string, section: SettingsSection, field: string) => `${projectId}/${section}/${field}`;

export function draftedSections(projectId: string): string {
  const prefix = `${projectId}/`;
  return [...new Set([...drafts.keys()].filter((key) => key.startsWith(prefix)).map((key) => key.split("/")[1]))].sort().join(" ");
}

export function setSettingsDraft(projectId: string, section: SettingsSection, field: string, value: unknown) {
  write(draftKey(projectId, section, field), value);
}

export function forgetSettingsDrafts(projectId: string) {
  for (const key of [...drafts.keys()]) if (key.startsWith(`${projectId}/`)) write(key, undefined);
}

export function readSettingsDraft<Value>(projectId: string, section: SettingsSection, field: string): Value | undefined {
  return drafts.get(draftKey(projectId, section, field)) as Value | undefined;
}

export function useSettingsDraft<Value>(projectId: string, section: SettingsSection, field: string) {
  const read = () => readSettingsDraft<Value>(projectId, section, field);
  const value = useSyncExternalStore(subscribe, read, read);
  const setValue = useCallback((next: Value | undefined) => setSettingsDraft(projectId, section, field, next), [projectId, section, field]);
  return [value, setValue] as const;
}

export function useTextDraft(projectId: string, section: SettingsSection, field: string, saved = "") {
  const [draft, setDraft] = useSettingsDraft<string>(projectId, section, field);
  const setText = useCallback((next: string) => setDraft(next === saved ? undefined : next), [setDraft, saved]);
  const discard = useCallback(() => setDraft(undefined), [setDraft]);
  return [draft ?? saved, setText, discard] as const;
}

export function useDraftedSections(projectId: string) {
  const sections = useSyncExternalStore(subscribe, () => draftedSections(projectId));
  return new Set(sections.split(" ") as SettingsSection[]);
}
