import type { PanelId } from "./layout";

export type ShortcutAction =
  | { kind: "run" }
  | { kind: "show"; panel: PanelId }
  | { kind: "toggle-explorer" }
  | { kind: "describe" };

export type ShortcutEvent = {
  key: string;
  metaKey: boolean;
  ctrlKey: boolean;
  inTextEntry: boolean;
};

const panelKeys = new Map<string, PanelId>([
  ["1", "code"],
  ["2", "data"],
  ["3", "files"],
  ["4", "auth"],
  ["u", "preview"],
]);

export function shortcutFor(event: ShortcutEvent): ShortcutAction | null {
  if (!event.metaKey && !event.ctrlKey) return null;
  if (event.key === "Enter") return event.inTextEntry ? null : { kind: "run" };

  const key = event.key.toLowerCase();
  if (key === "b") return { kind: "toggle-explorer" };
  if (key === "j") return { kind: "describe" };
  const panel = panelKeys.get(key);
  return panel ? { kind: "show", panel } : null;
}

const textEntrySelector = "input, textarea, select, [contenteditable=''], [contenteditable='true'], .cm-editor";

export function inTextEntry(target: EventTarget | null): boolean {
  return target instanceof Element && target.closest(textEntrySelector) !== null;
}
